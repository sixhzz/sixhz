//! The application: its state, what the interface can ask for, and the frame around the pages.

use crate::covers::Covers;
use crate::crossfeed::Crossfeed;
use crate::eq::Equalizer;
use crate::library::{self, Library, ScanEvent, Track};
use crate::listens::Listen;
use crate::loudness::{Leveling, Levels};
use crate::onward::AtEnd;
use crate::open::{self, News, Opener};
use crate::output::{self, DeviceInfo};
use crate::pages::PageState;
use crate::player::Player;

use crate::queue::{Entry, Repeat, SavedQueue};
use crate::recap::RecapPage;
use crate::servers::Servers;
use crate::signal::{signal_chain, source_text};
use crate::sound::{self, Sounds};
use crate::source::{LocalFiles, Sources, TrackId};
use crate::store::{Playlist, Settings, Store};
use crate::streaming::{Desk, Online, Service};
use crate::sync;
use crate::vibe::VibePage;
use crate::widgets::*;
use eframe::egui::{
    self, Align, Align2, Context, Key, Layout, Modifiers, Rect, RichText, Sense, TextEdit, Ui,
    Vec2, pos2, vec2,
};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Every keyboard shortcut, for the "Atalhos" dialog and the settings page.
pub const SHORTCUTS: [(&str, &str); 15] = [
    ("Espaço", "Tocar ou pausar"),
    ("Ctrl + →", "Próxima faixa"),
    ("Ctrl + ←", "Faixa anterior"),
    ("Shift + →", "Avançar 10 segundos"),
    ("Shift + ←", "Voltar 10 segundos"),
    ("Ctrl + ↑", "Aumentar o volume"),
    ("Ctrl + ↓", "Diminuir o volume"),
    ("Ctrl + M", "Tirar ou devolver o som"),
    ("Ctrl + Shift + M", "Mini player"),
    ("Ctrl + F", "Buscar"),
    ("Alt + ←", "Voltar à página anterior"),
    ("Ctrl + +", "Aumentar a interface"),
    ("Ctrl + −", "Diminuir a interface"),
    ("Ctrl + 0", "Interface no tamanho normal"),
    ("F1", "Ver os atalhos"),
];

#[derive(Clone, PartialEq, Debug)]
pub enum View {
    Home,
    Albums,
    /// The album that holds this track.
    Album(TrackId),
    Artists,
    Artist(String),
    Tracks,
    Favorites,
    Playlist(usize),
    /// One of the playlists that make themselves, or the list of them.
    Smart(Option<crate::smart::Rule>),
    /// One that makes itself from a rule of the listener, by its place.
    Own(usize),
    /// The same song in more than one file.
    Twins,
    Recap,
    Vibe,
    Equalizer,
    /// The words of the track playing.
    Lyrics,
    Streaming,
    Settings,
}

impl View {
    /// Shown only in the advanced mode.
    fn is_advanced(&self) -> bool {
        matches!(
            self,
            View::Twins
                | View::Own(_)
                | View::Recap
                | View::Vibe
                | View::Equalizer
                | View::Lyrics
                | View::Streaming
        )
    }

    /// The same page after its files moved.
    fn relink(&mut self, moved: &HashMap<TrackId, TrackId>) {
        if let View::Album(id) = self
            && let Some(new) = moved.get(id)
        {
            id.clone_from(new);
        }
    }
}

/// Pages collect these while they are drawn; they run once the frame is done.
pub enum Action {
    Go(View),
    Back,
    /// Shows the tracks that sound like this one.
    Vibe(TrackId),
    /// Opens the window with what is known of the file.
    Details(Arc<Track>),
    /// Opens the window with the picture to share of the track.
    Card(Arc<Track>),
    Spectrum(Arc<Track>),
    /// Opens the window that makes copies in another format.
    Convert(Vec<Arc<Track>>),
    /// Compares an album with the rips of others: its title and its tracks.
    Rip(String, Vec<Arc<Track>>),
    Play(Vec<Arc<Track>>, usize),
    PlayShuffled(Vec<Arc<Track>>),
    PlayInOrder(Vec<Arc<Track>>, usize),
    PlayNext(Vec<Arc<Track>>),
    Enqueue(Vec<Arc<Track>>),
    ToggleFavorite(TrackId),
    /// Gives a track 1 to 5 stars, or takes them away with 0.
    Rate(TrackId, u8),
    AddToPlaylist(usize, Vec<TrackId>),
    AskNewPlaylist(Vec<TrackId>),
    RemoveFromPlaylist(usize, usize),
    /// In a playlist, moves the track at `from` so that it ends up at `to`. Both are places in
    /// `Playlist::tracks`, which also holds the files that are missing.
    MoveInPlaylist(usize, usize, usize),
    AskRenamePlaylist(usize),
    AskDeletePlaylist(usize),
    DeleteRule(usize),
    PickFolder,
    RemoveFolder(usize),
    Rescan,
    /// Decodes every file to find the damaged ones, or stops doing it.
    Verify(bool),
    SetOutput(Option<String>, bool),
    /// The most the volume may be on the output with this id, in percent.
    SetLimit(String, u8),
    /// Basic, or advanced.
    SetBasic(bool),
    /// The rate of exclusive mode, `None` for each file's own.
    SetOutRate(Option<u32>),
    /// The highest rate to double the one of each file up to.
    SetUpsampling(Option<u32>),
    SetDsd(crate::dsd::Way, bool),
    /// Plays on a speaker on the network instead.
    Cast(Box<crate::cast::Device>),
    RefreshDevices,
    SetTheme(&'static str),
    /// The size of the whole interface, 1.0 being the usual one.
    SetZoom(f32),
    SetAtEnd(AtEnd),
    SetCrossfade(u8),
    SetMeter(bool),
    /// Looks for lyrics on lrclib.net when the files have none.
    SetOnlineLyrics(bool),
    SetOnlineAbout(bool),
    SetLeveling(Leveling),
}

enum Dialog {
    NewPlaylist {
        name: String,
        tracks: Vec<TrackId>,
    },
    RenamePlaylist {
        name: String,
        at: usize,
    },
    DeletePlaylist(usize),
    /// Something about the saved data that must not go by unseen.
    Notice(String),
    Shortcuts,
}

/// What is being saved, in the messages about it.
const SETTINGS: &str = "seus ajustes";
const QUEUE: &str = "a fila";
const SOUNDS: &str = "a análise das músicas";
const LEVELS: &str = "o volume das faixas";
const DYNAMICS: &str = "a faixa dinâmica das músicas";
const VERIFIED: &str = "a verificação dos arquivos";
const ORIGINS: &str = "a análise da origem dos arquivos";
const LISTENS: &str = "o que você ouviu";
const LIBRARY: &str = "a biblioteca";
/// How long a save that failed waits before it is tried again.
const RETRY: Duration = Duration::from_secs(30);

/// What the "Desfazer" button of the toast brings back.
enum Undo {
    /// The queue as it was, and the entry after which nothing was to be added then.
    Queue(Vec<Entry>, Option<u64>),
    /// The playlist, the place in it and the track.
    PlaylistTrack(usize, usize, TrackId),
    /// The place of a deleted playlist, and whether it was open.
    Playlist(usize, Playlist, bool),
    /// The place of a deleted rule.
    Rule(usize, crate::rules::Own),
    /// A folder taken out of the settings. Its music stays in the library until the toast is gone.
    Folder(usize, PathBuf),
}

impl Undo {
    /// Follows files that moved, so what comes back is in the library. `find` gives a moved
    /// track's new place.
    fn relink(
        &mut self,
        moved: &HashMap<TrackId, TrackId>,
        find: impl Fn(&TrackId) -> Option<Arc<Track>>,
    ) {
        let follow = |id: &mut TrackId| {
            if let Some(new) = moved.get(id) {
                id.clone_from(new);
            }
        };
        match self {
            Undo::Queue(entries, _) => {
                for e in entries {
                    if let Some(track) = find(&e.track.id) {
                        e.track = track;
                    }
                }
            }
            Undo::PlaylistTrack(_, _, id) => follow(id),
            Undo::Playlist(_, playlist, _) => playlist.tracks.iter_mut().for_each(follow),
            Undo::Folder(..) | Undo::Rule(..) => {}
        }
    }
}

const UNDO_TIME: Duration = Duration::from_secs(8);

/// Rows and section titles of the queue panel, so that only the ones in sight are drawn.
struct QueueRows {
    count: usize,
    /// Index of the entry that is playing.
    current: Option<usize>,
    /// Where the tracks the app added by itself begin, after the last one the listener chose.
    similar: usize,
}

const QUEUE_ROW: f32 = 48.0;
const QUEUE_TITLE: f32 = 30.0;

impl QueueRows {
    fn new(entries: &[Entry], playing: Option<u64>) -> QueueRows {
        let current = playing.and_then(|u| entries.iter().position(|e| e.uid == u));
        let next = current.map_or(0, |c| c + 1);
        let chosen = entries[next..].iter().rposition(|e| !e.auto);
        QueueRows {
            count: entries.len(),
            current,
            similar: chosen.map_or(next, |i| next + i + 1),
        }
    }

    /// Where the entries still to come begin.
    fn next(&self) -> usize {
        self.current.map_or(0, |c| c + 1)
    }

    /// Each section title, with the entry it comes before.
    fn titles(&self) -> Vec<(usize, &'static str)> {
        let mut titles = Vec::new();
        if let Some(c) = self.current {
            titles.push((c, "Tocando agora"));
        }
        if self.next() < self.similar {
            titles.push((self.next(), "A seguir"));
        }
        if self.similar < self.count {
            titles.push((self.similar, "Músicas parecidas"));
        }
        titles
    }

    /// The top of entry `i`, below the titles before it.
    fn top(&self, i: usize) -> f32 {
        let titles = self.titles().iter().filter(|t| t.0 <= i).count();
        i as f32 * QUEUE_ROW + titles as f32 * QUEUE_TITLE
    }

    /// The entry at this height.
    fn at(&self, y: f32) -> usize {
        let mut i = ((y / QUEUE_ROW).max(0.0) as usize).min(self.count.saturating_sub(1));
        while i > 0 && self.top(i) > y {
            i -= 1;
        }
        i
    }

    /// Where an entry dropped at this height goes: always among the ones still to come.
    fn drop_at(&self, y: f32) -> usize {
        let i = self.at(y);
        let below = y > self.top(i) + QUEUE_ROW / 2.0;
        (i + below as usize).clamp(self.next(), self.count)
    }
}

pub struct App {
    pub player: Player,
    pub store: Store,
    pub settings: Settings,
    pub lib: Arc<Library>,
    pub servers: Servers,
    /// The version of the servers that is in the library.
    served: u64,
    pub server_form: crate::servers_page::Form,
    /// Says what plays after the queue.
    guide: crate::onward::Guide,
    /// The impulse of the room correction, once it was needed.
    pub room: Option<Arc<crate::room::Impulse>>,
    pub room_file: crate::room_page::Import,
    pub covers: Covers,
    /// The pages of Qobuz and Tidal, and the one that is open.
    pub desks: [Desk; 2],
    pub service: Service,
    /// Everything heard so far, here and on the phone, in the order it became known.
    pub listens: Vec<Listen>,
    /// Finds the songs that the phone names. See `sync_pc.rs`.
    pub songs: sync::Index,
    pub recap: RecapPage,
    pub smart: crate::smart_page::SmartPage,
    pub rules: crate::rules::OwnPage,
    pub twins: crate::twins_page::TwinsPage,
    pub sounds: Sounds,
    pub levels: Levels,
    /// The `Levels::version` the player last got.
    levels_sent: u64,
    pub dynamics: crate::dr::Dynamics,
    pub origins: crate::origin::Origins,
    pub spectrum: Option<crate::spectrum::Look>,
    pub rip: Option<crate::rip::Check>,
    pub converter: crate::convert_page::Converter,
    pub verifier: crate::verify::Verifier,
    pub organizer: crate::organize::Organizer,
    /// The window "Detalhes do arquivo", while it is open.
    pub details: Option<crate::details::Details>,
    pub vibe: VibePage,
    pub lyrics: crate::lyrics::Panel,
    pub about: crate::about::Lookup,
    pub pages: PageState,
    /// The queue entry after which nothing is added: there was nothing left, or it was emptied.
    stop_after: Option<u64>,
    pub sleep: crate::sleep::Sleep,
    pub view: View,
    /// Earlier pages, each with what was being searched there.
    back: Vec<(View, String)>,
    pub search: String,
    show_queue: bool,
    pub mini: crate::mini::Mini,
    /// Scroll the queue to the track that is playing, because the panel was just opened.
    queue_jump: bool,
    /// The queue entry being dragged to another place.
    queue_drag: Option<u64>,
    scan: Option<Receiver<ScanEvent>>,
    pub scanned: usize,
    /// What the last scan could not read, and why.
    pub unreadable: Vec<(PathBuf, String)>,
    /// New and removed tracks since the listener asked for a scan.
    asked: Option<(usize, usize)>,
    /// Tracks gone in this session, which may still turn up somewhere else.
    gone: Vec<Arc<Track>>,
    /// The library is being read from nothing: the saved queue and measures wait for it.
    held: bool,
    rescan_after: bool,
    picked: Option<Receiver<Option<PathBuf>>>,
    pub profile: crate::eq_page::Import,
    opener: Opener,
    pub devices: Vec<DeviceInfo>,
    /// The one Windows uses when none is chosen.
    default_device: Option<String>,
    /// The device changes the list above has seen.
    devices_seen: u64,
    /// The output whose equalizer is shown. See [`Player::heard_on`].
    heard_at: String,
    pub actions: Vec<Action>,
    toast: Option<(String, Instant)>,
    undo: Option<(String, Instant, Undo)>,
    seeking: Option<f32>,
    /// The volume before it was silenced, and the ASIO driver it was the one of.
    before_mute: (Option<String>, f32),
    dialog: Option<Dialog>,
    started: u64,
    /// When the settings changed, until they are saved.
    pub dirty: Option<Instant>,
    /// What could not be saved, and when that was last tried.
    failing: HashMap<&'static str, Instant>,
    /// Heard and counted, but not on disk yet.
    unsaved_listens: Vec<Listen>,
    library_unsaved: bool,
    media: Option<Media>,
    taskbar: crate::taskbar::Taskbar,
    pub hotkeys: crate::hotkeys::Hotkeys,
    pub game: crate::game::Game,
    pub remote: crate::remote::Remote,
    pub discord: crate::discord::Discord,
    pub social: crate::social::Social,
    pub sources: Sources,
    pub speakers: crate::cast::Finder,
    /// Serves the music to the speaker, from the first time one is chosen.
    cast_media: Option<Arc<crate::cast_media::MediaServer>>,
    /// The queue as it is on disk, and when and in which state that was checked.
    saved_queue: SavedQueue,
    queue_checked: (Instant, bool),
}

/// In the basic mode DSD always becomes PCM.
fn dsd_way(settings: &Settings) -> crate::dsd::Way {
    match settings.basic {
        true => crate::dsd::Way::Pcm,
        false => settings.dsd,
    }
}

/// The Windows media overlay and the keyboard's media keys.
struct Media {
    controls: MediaControls,
    events: Receiver<MediaControlEvent>,
    shown: Option<(u64, bool)>,
}

impl Media {
    fn new(cc: &eframe::CreationContext<'_>) -> Option<Media> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Win32(handle) = cc.window_handle().ok()?.as_raw() else {
            return None;
        };
        let mut controls = MediaControls::new(PlatformConfig {
            display_name: "sixhz",
            dbus_name: "sixhz",
            hwnd: Some(handle.hwnd.get() as *mut std::ffi::c_void),
        })
        .ok()?;
        let (tx, events) = mpsc::channel();
        let ctx = cc.egui_ctx.clone();
        controls
            .attach(move |e| {
                let _ = tx.send(e);
                ctx.request_repaint();
            })
            .ok()?;
        Some(Media {
            controls,
            events,
            shown: None,
        })
    }
}

/// Puts the window back where it was, with everything in it at the size the listener chose.
fn restore_window(cc: &eframe::CreationContext<'_>, settings: &Settings) {
    // The shortcuts change the zoom themselves, so that it is remembered.
    cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
    cc.egui_ctx.set_zoom_factor(sane_zoom(settings.zoom));
    settings.window.restore(cc);
}

fn sane_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(0.5, 2.0)
    } else {
        1.0
    }
}

/// How far the mouse wheel turned, in notches.
fn wheel_notches(input: &egui::InputState) -> f32 {
    if input.modifiers.command {
        return 0.0;
    }
    let notches = |event: &egui::Event| match event {
        egui::Event::MouseWheel { unit, delta, .. } => match unit {
            egui::MouseWheelUnit::Line => delta.y,
            egui::MouseWheelUnit::Page => delta.y * 3.0,
            egui::MouseWheelUnit::Point => delta.y / 50.0,
        },
        _ => 0.0,
    };
    input.events.iter().map(notches).sum()
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, mut store: Store) -> App {
        let settings = store.settings();
        crate::theme::choose(&settings.theme);
        install_fonts(&cc.egui_ctx);
        install_theme(&cc.egui_ctx);
        restore_window(cc, &settings);
        let wake = cc.egui_ctx.clone();
        let servers = Servers::open(store.dir(), move || wake.request_repaint());
        let sources = Sources::new(vec![
            Box::new(LocalFiles),
            Box::new(Online),
            Box::new(servers.clone()),
        ]);
        let mut player = Player::new(sources.clone());
        player.set_volume(settings.volume);
        player.set_limits(limits_of(&settings));
        player.set_asio_volumes(settings.asio_volumes.clone().into_iter().collect());
        // The basic mode leaves the sound as it comes, through the mixer of Windows.
        player.set_dsd(dsd_way(&settings), settings.dsd_level);
        let (device, exclusive) = settings.output();
        player.set_output(device, exclusive);
        if !settings.basic {
            player.set_out_rate(settings.aim());
            player.set_equalizer(settings.equalizer.clone());
            player.set_crossfade(settings.crossfade);
            player.set_shaping(settings.shaping.clone());
            player.set_effect(settings.effect);
        }
        player.readout().turn_off(settings.basic);
        let dir = store.dir().to_path_buf();
        let (work, measures) = crate::analysis::start(&cc.egui_ctx, sources.clone(), dir);
        let mut tracks = store.tracks();
        // Without the library, the queue and the measures would be thrown away as unknown.
        let held = tracks.is_empty() && !settings.folders.is_empty();
        let served = servers.version();
        tracks.extend(servers.tracks());
        let mut app = App {
            player,
            lib: Arc::new(Library::new(tracks)),
            servers,
            served,
            server_form: Default::default(),
            guide: Default::default(),
            room: None,
            room_file: Default::default(),
            listens: store.listens(),
            songs: Default::default(),
            recap: RecapPage::default(),
            smart: Default::default(),
            rules: Default::default(),
            twins: Default::default(),
            sounds: Sounds::new((work.clone(), measures.sounds)),
            levels: Levels::new((work.clone(), measures.loudness)),
            levels_sent: 0,
            dynamics: crate::dr::Dynamics::new((work.clone(), measures.dr)),
            origins: crate::origin::Origins::new((work, measures.origin)),
            spectrum: None,
            rip: None,
            verifier: crate::verify::Verifier::new(store.verified()),
            organizer: Default::default(),
            converter: Default::default(),
            details: None,
            vibe: VibePage::default(),
            lyrics: crate::lyrics::Panel::new(store.dir()),
            about: Default::default(),
            pages: PageState::default(),
            stop_after: None,
            sleep: Default::default(),
            opener: Opener::new(&cc.egui_ctx, store.dir()),
            store,
            covers: Covers::new(&cc.egui_ctx, sources.clone()),
            sources,
            desks: Service::ALL.map(Desk::new),
            service: Service::default(),
            view: View::Home,
            back: Vec::new(),
            search: String::new(),
            show_queue: false,
            mini: Default::default(),
            queue_jump: false,
            queue_drag: None,
            scan: None,
            scanned: 0,
            unreadable: Vec::new(),
            asked: None,
            gone: Vec::new(),
            held,
            rescan_after: false,
            picked: None,
            profile: Default::default(),
            devices: output::list_devices(),
            default_device: output::default_device(),
            devices_seen: 0,
            heard_at: String::new(),
            actions: Vec::new(),
            toast: None,
            undo: None,
            seeking: None,
            before_mute: (None, settings.volume.max(0.5)),
            dialog: None,
            started: 0,
            dirty: None,
            failing: HashMap::new(),
            unsaved_listens: Vec::new(),
            library_unsaved: false,
            media: Media::new(cc),
            taskbar: crate::taskbar::Taskbar::new(cc),
            hotkeys: Default::default(),
            game: Default::default(),
            remote: Default::default(),
            discord: Default::default(),
            social: Default::default(),
            speakers: Default::default(),
            cast_media: None,
            saved_queue: SavedQueue::default(),
            queue_checked: (Instant::now(), false),
            settings,
        };
        app.share_equalizers();
        app.expect_output();
        app.apply_room();
        app.saved_queue = app.store.queue();
        if !app.held {
            app.restore_queue();
        }
        let protecting = app.store.is_protecting().then(|| {
            "Não foi possível ler seus dados salvos. Eles foram mantidos como estavam, \
             e as mudanças de agora podem não ser salvas."
                .to_string()
        });
        if let Some(text) = app.store.take_notice().or(protecting) {
            app.dialog = Some(Dialog::Notice(text));
        }
        if !app.settings.folders.is_empty() {
            app.start_scan();
        }
        app.servers.freshen();
        app
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Where the data of this copy is kept.
    pub fn data_folder(&self) -> &std::path::Path {
        self.store.dir()
    }

    pub fn start_scan(&mut self) {
        if self.scan.is_some() {
            self.rescan_after = true;
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (folders, known) = (self.settings.folders.clone(), self.lib.files());
        self.scanned = 0;
        self.scan = Some(rx);
        std::thread::spawn(move || library::scan(&folders, known, now(), &tx));
    }

    fn restore_queue(&mut self) {
        let lib = self.lib.clone();
        self.player
            .restore(&self.saved_queue, |id| lib.track(id).cloned());
        self.follow_measures();
        self.verifier.list_problems(&self.lib);
    }

    /// Measures what the library has new. The basic mode has no use for any of it, and then not
    /// even what was measured before is read.
    fn follow_measures(&mut self) {
        if self.settings.basic {
            return;
        }
        self.sounds.follow(&self.lib);
        self.dynamics.follow(&self.lib);
        self.origins.follow(&self.lib);
        self.follow_levels();
    }

    /// The output that is chosen and there, or else that of Windows.
    pub fn output_id(&self) -> Option<&String> {
        let chosen = self.settings.device.as_ref();
        let basic = self.settings.basic;
        let there = |id: &&String| {
            self.devices.iter().any(|d| d.id == **id) && !(basic && id.starts_with(output::ASIO))
        };
        chosen.filter(there).or(self.default_device.as_ref())
    }

    fn expect_output(&self) {
        if let Some(id) = self.output_id() {
            self.player.expect_output(id);
            self.player.heard_on(id);
        }
    }

    /// Gives the player the equalizer of each output, when they have their own.
    fn share_equalizers(&self) {
        let own = self.settings.own_equalizers && !self.settings.basic;
        let all = || self.settings.equalizers.clone().into_iter().collect();
        self.player.set_own_equalizers(own.then(all));
    }

    /// Shows the equalizer of the output that plays now. One that is new starts with that of now.
    fn follow_own_equalizer(&mut self) {
        let at = self.player.heard_at();
        if at == self.heard_at {
            return;
        }
        self.heard_at = at;
        if !self.settings.own_equalizers || self.settings.basic {
            return;
        }
        match self.settings.equalizers.get(&self.heard_at) {
            Some(own) => self.settings.equalizer = own.clone(),
            None => self.keep_own_equalizer(),
        }
        self.player.set_equalizer(self.equalizer());
        self.changed();
    }

    /// What the equalizer is now belongs to the output of now.
    fn keep_own_equalizer(&mut self) {
        if self.settings.own_equalizers && !self.settings.basic && !self.heard_at.is_empty() {
            let (at, own) = (self.heard_at.clone(), self.settings.equalizer.clone());
            self.settings.equalizers.insert(at, own);
            self.share_equalizers();
        }
    }

    pub fn set_own_equalizers(&mut self, own: bool) {
        self.settings.own_equalizers = own;
        self.keep_own_equalizer();
        self.share_equalizers();
        self.changed();
    }

    pub fn set_shaping(&mut self, shaping: crate::shape::Shaping) {
        self.settings.shaping = shaping;
        self.apply_shaping();
        self.changed();
    }

    fn apply_shaping(&self) {
        self.player.set_shaping(match self.settings.basic {
            true => Default::default(),
            false => self.settings.shaping.clone(),
        });
    }

    fn look_at_devices(&mut self) {
        self.devices = output::list_devices();
        self.default_device = output::default_device();
        self.expect_output();
    }

    fn set_limit(&mut self, id: String, percent: u8) {
        if percent >= 100 {
            self.settings.limits.remove(&id);
        } else {
            self.settings.limits.insert(id, percent);
        }
        self.player.set_limits(limits_of(&self.settings));
        self.changed();
    }

    /// Every setting stays as it is: the basic mode only does not use those of the advanced one.
    fn set_basic(&mut self, basic: bool, ctx: &Context) {
        if basic == self.settings.basic {
            return;
        }
        self.settings.basic = basic;
        self.changed();
        self.player.readout().turn_off(basic);
        self.player.set_equalizer(self.equalizer());
        self.player.set_crossfade(self.crossfade());
        self.apply_room();
        self.apply_shaping();
        self.share_equalizers();
        self.player
            .set_dsd(dsd_way(&self.settings), self.settings.dsd_level);
        let wanted = self.settings.output();
        let rate = self.settings.aim();
        // Opening the device again would cut the sound for nothing.
        if self.player.output() != wanted {
            self.player.set_output(wanted.0, wanted.1);
            self.expect_output();
        }
        if self.player.out_rate() != rate {
            self.player.set_out_rate(rate);
        }
        if basic {
            self.save_sounds();
            self.save_levels();
            self.save_dynamics();
            self.save_origins();
            self.spectrum = None;
            self.rip = None;
            self.verifier.cancel();
            self.measure_anew(ctx);
            self.vibe = VibePage::default();
            self.recap = RecapPage::default();
            self.lyrics = crate::lyrics::Panel::new(self.store.dir());
            self.desks = Service::ALL.map(Desk::new);
            self.speakers = Default::default();
            // A browser that plays belongs to the remote control, which stays.
            if self.player.casting().is_some_and(|d| !d.is_browser()) {
                self.player.stop_cast();
            }
        } else {
            if !self.held {
                self.follow_measures();
            }
        }
        self.levels_sent = 0;
    }

    /// Lets go of everything measured, which is on disk, and of the thread that measures.
    fn measure_anew(&mut self, ctx: &Context) {
        let dir = self.store.dir().to_path_buf();
        let (work, measures) = crate::analysis::start(ctx, self.sources.clone(), dir);
        self.sounds = Sounds::new((work.clone(), measures.sounds));
        self.levels = Levels::new((work.clone(), measures.loudness));
        self.dynamics = crate::dr::Dynamics::new((work.clone(), measures.dr));
        self.origins = crate::origin::Origins::new((work, measures.origin));
    }

    /// The speed and the reverb that act. They start the track again from where it is, so it waits
    /// until a slider is let go of.
    fn follow_effect(&self, ctx: &Context) {
        let wanted = match self.settings.basic {
            true => Default::default(),
            false => self.settings.effect.sane(),
        };
        if wanted != self.player.effect() && !ctx.input(|i| i.pointer.any_down()) {
            self.player.set_effect(wanted);
        }
    }

    /// What a key asks from any program.
    pub fn obey(&mut self, order: crate::hotkeys::Order) {
        use crate::hotkeys::Order;
        match order {
            Order::Toggle => self.player.toggle(),
            Order::Next => self.player.next(),
            Order::Previous => self.player.previous(),
            Order::Louder => self.step_volume(1.0),
            Order::Softer => self.step_volume(-1.0),
            Order::Mute => self.toggle_mute(),
        }
    }

    /// The equalizer that acts: none in the basic mode.
    fn equalizer(&self) -> Equalizer {
        match self.settings.basic {
            true => Equalizer::default(),
            false => self.settings.equalizer.clone(),
        }
    }

    /// How the loudness is evened out now: not at all in the basic mode.
    fn leveling(&self) -> Leveling {
        match self.settings.basic {
            true => Leveling::Off,
            false => self.settings.leveling,
        }
    }

    fn finish_scan(&mut self, mut tracks: Vec<Track>, unreadable: Vec<(PathBuf, String)>) {
        self.scan = None;
        let (mut new, mut removed) = (0, 0);
        // Most of the time nothing changed, and then nothing has to be redone.
        if !self.lib.is_made_of(&tracks) {
            let mut old = self.lib.files();
            old.extend(self.gone.iter().cloned());
            let moved = library::relink(&old, &tracks);
            keep_dates(&mut tracks, &old, &moved);
            self.add_served(&mut tracks);
            let lib = Arc::new(Library::new(tracks));
            let places: HashSet<&TrackId> = moved.values().collect();
            let is_new = |t: &&Arc<Track>| self.lib.track(&t.id).is_none();
            new = (lib.tracks.iter().filter(is_new))
                .filter(|t| !places.contains(&t.id))
                .count();
            let is_gone = |t: &Arc<Track>| lib.track(&t.id).is_none() && !moved.contains_key(&t.id);
            removed = self.lib.tracks.iter().filter(|t| is_gone(t)).count();
            self.gone = old.into_iter().filter(is_gone).collect();
            self.lib = lib;
            self.covers.clear();
            self.follow_moved(&moved);
            self.find_songs_from_phone();
            if !self.held {
                self.follow_measures();
            }
            self.library_unsaved = true;
        }
        if self.held && !self.lib.files().is_empty() {
            self.held = false;
            // Unless something was opened meanwhile.
            if self.player.entries().is_empty() {
                self.restore_queue();
            } else {
                self.follow_measures();
            }
        }
        self.unreadable = unreadable;
        self.verifier.list_problems(&self.lib);
        if let Some(asked) = &mut self.asked {
            *asked = (asked.0 + new, asked.1 + removed);
        }
        if std::mem::take(&mut self.rescan_after) {
            self.start_scan();
        } else {
            let mut text = self.asked.take().map(|(n, r)| scan_result(n, r));
            if !self.unreadable.is_empty() {
                let unread = count(
                    self.unreadable.len(),
                    "arquivo não pôde ser lido",
                    "arquivos não puderam ser lidos",
                );
                let before = text.map_or(String::new(), |t| t + ". ");
                text = Some(format!("{before}{unread}. Veja quais em Ajustes."));
            }
            if let Some(text) = text {
                self.notify(text);
            }
        }
        // After the message: a failure to save must be seen.
        if self.library_unsaved {
            self.save_library();
        }
    }

    /// What the servers have goes with the files, from now on as it is now.
    fn add_served(&mut self, tracks: &mut Vec<Track>) {
        self.served = self.servers.version();
        tracks.extend(self.servers.tracks());
    }

    /// The library again, after a server came, went or was read.
    fn join_servers(&mut self) {
        let mut tracks: Vec<Track> = self.lib.files().iter().map(|t| Track::clone(t)).collect();
        self.add_served(&mut tracks);
        self.lib = Arc::new(Library::new(tracks));
        self.covers.clear();
        let lib = self.lib.clone();
        self.player.relink(|id| lib.track(id).cloned());
        if !self.held {
            self.follow_measures();
        }
    }

    fn scan_failed(&mut self) {
        self.scan = None;
        self.asked = None;
        crate::log::write("the scan of the music folders stopped before its end");
        self.notify("A leitura das suas músicas parou no meio. Tente de novo nos Ajustes.");
        if std::mem::take(&mut self.rescan_after) {
            self.start_scan();
        }
    }

    /// Playlists, favourites, measures, the queue, what can be undone and the pages go where the
    /// files went.
    fn follow_moved(&mut self, moved: &HashMap<TrackId, TrackId>) {
        if moved.is_empty() {
            return;
        }
        if self.settings.relink(moved) {
            self.changed();
            self.save();
        }
        self.sounds.relink(moved);
        self.save_sounds();
        self.levels.relink(moved);
        self.save_levels();
        self.dynamics.relink(moved);
        self.save_dynamics();
        self.origins.relink(moved);
        self.save_origins();
        let lib = self.lib.clone();
        let find = |id: &TrackId| lib.track(moved.get(id)?).cloned();
        self.player.relink(find);
        self.save_queue();
        if let Some((_, _, undo)) = &mut self.undo {
            undo.relink(moved, find);
        }
        self.view.relink(moved);
        for (view, _) in &mut self.back {
            view.relink(moved);
        }
    }

    /// Files that went to the Recycle Bin leave their place in the lists to the ones that stay.
    pub fn replace_files(&mut self, instead: &HashMap<TrackId, TrackId>) {
        if self.settings.relink(instead) {
            self.changed();
            self.save();
        }
        let lib = self.lib.clone();
        let find = |id: &TrackId| lib.track(instead.get(id)?).cloned();
        self.player.relink(find);
        self.save_queue();
        if let Some((_, _, undo)) = &mut self.undo {
            undo.relink(instead, find);
        }
        self.view.relink(instead);
        for (view, _) in &mut self.back {
            view.relink(instead);
        }
    }

    fn save_library(&mut self) {
        // The library must not name the new places before the settings do.
        if self.dirty.is_some() {
            self.save();
        }
        if self.dirty.is_some() || self.waiting(LIBRARY) {
            return;
        }
        let result = self.store.save_tracks(&self.lib.files());
        if self.saved(LIBRARY, result) {
            self.library_unsaved = false;
        }
    }

    /// A save that failed a moment ago is not tried again yet.
    fn waiting(&self, what: &str) -> bool {
        self.failing.get(what).is_some_and(|t| t.elapsed() < RETRY)
    }

    /// Tells about a save that failed, once until it works again.
    fn saved(&mut self, what: &'static str, result: anyhow::Result<()>) -> bool {
        match result {
            Ok(()) => {
                self.failing.remove(what);
                true
            }
            Err(e) => {
                if self.failing.insert(what, Instant::now()).is_none() {
                    let text = format!("Não foi possível salvar {what}: {e}");
                    crate::log::write(&text);
                    self.notify(text);
                }
                false
            }
        }
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    pub fn changed(&mut self) {
        self.dirty.get_or_insert_with(Instant::now);
    }

    fn save(&mut self) {
        if self.waiting(SETTINGS) {
            return;
        }
        self.settings.volume = self.player.local_volume();
        let volumes = self.player.asio_volumes();
        self.settings.asio_volumes = volumes.into_iter().collect();
        let result = self.store.save_settings(&self.settings);
        if self.saved(SETTINGS, result) {
            self.dirty = None;
        }
    }

    fn save_queue(&mut self) {
        self.queue_checked = (Instant::now(), self.player.is_playing());
        // Until the library is back, the queue on disk is the only one.
        if self.held && self.player.entries().is_empty() {
            return;
        }
        let queue = self.player.save();
        if queue == self.saved_queue {
            self.failing.remove(QUEUE);
            return;
        }
        if self.waiting(QUEUE) {
            return;
        }
        let result = self.store.save_queue(&queue);
        if self.saved(QUEUE, result) {
            self.saved_queue = queue;
        }
    }

    pub fn set_equalizer(&mut self, equalizer: Equalizer) {
        self.settings.equalizer = equalizer;
        self.keep_own_equalizer();
        self.player.set_equalizer(self.equalizer());
        self.changed();
    }

    fn save_sounds(&mut self) {
        if self.waiting(SOUNDS) {
            return;
        }
        if let Some(sounds) = self.sounds.save() {
            let result = self.store.save_sounds(&sounds);
            if self.saved(SOUNDS, result) {
                self.sounds.saved();
            }
        }
    }

    fn save_levels(&mut self) {
        if self.waiting(LEVELS) {
            return;
        }
        if let Some(saved) = self.levels.save() {
            let result = self.store.save_loudness(&saved);
            if self.saved(LEVELS, result) {
                self.levels.saved();
            }
        }
    }

    fn save_dynamics(&mut self) {
        if self.waiting(DYNAMICS) {
            return;
        }
        if let Some(saved) = self.dynamics.save() {
            let result = self.store.save_dynamics(&saved);
            if self.saved(DYNAMICS, result) {
                self.dynamics.saved();
            }
        }
    }

    fn save_origins(&mut self) {
        if self.waiting(ORIGINS) {
            return;
        }
        if let Some(saved) = self.origins.save() {
            let result = self.store.save_origins(&saved);
            if self.saved(ORIGINS, result) {
                self.origins.saved();
            }
        }
    }

    fn save_verified(&mut self) {
        if self.waiting(VERIFIED) {
            return;
        }
        if let Some(saved) = self.verifier.save() {
            let result = self.store.save_verified(&saved);
            if self.saved(VERIFIED, result) {
                self.verifier.saved();
            }
        }
    }

    /// Measures loudness only for someone who wants it evened out.
    fn follow_levels(&mut self) {
        if self.leveling() != Leveling::Off {
            self.levels.follow(&self.lib);
        }
    }

    /// Gives the player the gains whenever they may have changed.
    fn send_levels(&mut self) {
        if self.levels.version() == self.levels_sent {
            return;
        }
        self.levels_sent = self.levels.version();
        let leveling = self.leveling();
        let table = match leveling {
            Leveling::Off => Default::default(),
            _ => Arc::new(self.levels.table(&self.lib)),
        };
        self.player.set_leveling(leveling, table);
    }

    pub fn add_listens(&mut self, new: Vec<Listen>) {
        self.listens.extend(new.iter().cloned());
        self.unsaved_listens.extend(new);
    }

    /// Listens count at once, and are written as soon as that works.
    /// Where the music and its covers come from, for other threads.
    pub fn sources(&self) -> Sources {
        self.sources.clone()
    }

    fn save_listens(&mut self) {
        let new = self.player.take_listens();
        if let Some(fm) = &self.social.lastfm {
            fm.played(&new);
        }
        self.add_listens(new);
        if self.unsaved_listens.is_empty() || self.waiting(LISTENS) {
            return;
        }
        let result = self.store.add_listens(&self.unsaved_listens);
        if self.saved(LISTENS, result) {
            self.unsaved_listens.clear();
        }
    }

    /// Before the queue ends, adds tracks like the last one the listener chose. Always that one, so
    /// the music does not drift away from it; when nothing like it is left, the one playing.
    fn keep_playing(&mut self) {
        // The library and the measures are not back yet: nothing would seem alike.
        if self.held {
            return;
        }
        let wanted = self.settings.ending() == AtEnd::Similar
            && self.player.is_playing()
            && self.player.repeat() == Repeat::Off;
        let Some(current) = self.player.current().filter(|_| wanted) else {
            return;
        };
        if self.stop_after == Some(current.uid) || self.sleep.ends_the_queue() {
            return;
        }
        let entries = self.player.entries();
        let at = entries.iter().position(|e| e.uid == current.uid);
        if at.is_none_or(|at| entries.len() - at > 3) {
            return;
        }
        let chosen = entries.iter().rfind(|e| !e.auto).unwrap_or(&current);
        if self.sounds.is_missing(&chosen.track.id) {
            self.sounds.hurry(&chosen.track.id);
            return;
        }
        let queued: HashSet<_> = entries.iter().map(|e| sound::song(&e.track)).collect();
        let luck = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64 | 1);
        for base in [&chosen.track, &current.track] {
            let mut next = self.sounds.similar(&self.lib, base, 40, luck);
            next.retain(|t| !queued.contains(&sound::song(t)));
            next.truncate(10);
            if !next.is_empty() {
                return self.player.continue_with(next);
            }
        }
        self.stop_after = Some(current.uid);
    }

    /// Tells the player what comes after the queue, unless the sleep timer ends with it.
    fn follow_ending(&mut self) {
        let goes_on = self.settings.ending() == AtEnd::Next && !self.sleep.ends_the_queue();
        let libs = if goes_on { vec![&self.lib] } else { vec![] };
        self.guide.follow(&self.player, &libs);
    }

    /// Tells the player which impulse corrects the sound, reading it when it is first needed.
    pub fn apply_room(&mut self) {
        let on = self.settings.room.on && !self.settings.basic;
        if on && self.room.is_none() {
            self.room = self.settings.room.load(self.store.dir());
        }
        self.player.set_room(self.room.clone().filter(|_| on));
    }

    pub fn data_dir(&self) -> PathBuf {
        self.store.dir().to_path_buf()
    }

    /// Only of the advanced mode.
    fn crossfade(&self) -> u8 {
        if self.settings.basic {
            0
        } else {
            self.settings.crossfade
        }
    }

    fn add_folder(&mut self, folder: PathBuf) {
        if !self.settings.folders.contains(&folder) {
            self.settings.folders.push(folder);
            self.changed();
        }
        self.start_scan();
    }

    /// Plays what was opened in Explorer or dropped on the window.
    fn open_paths(&mut self, ctx: &Context) {
        // Taken out, because a hidden window goes on showing the input of its last frame.
        let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        let dropped = dropped.iter().map(|f| f.path().to_path_buf()).collect();
        match self.opener.update(&self.lib, dropped) {
            None => {}
            Some(News::Reading) => self.notify("Lendo as músicas…"),
            Some(News::Found(found)) => {
                if found.unreadable > 0 {
                    self.notify(count(
                        found.unreadable,
                        "arquivo não pôde ser lido",
                        "arquivos não puderam ser lidos",
                    ));
                } else if found.tracks.is_empty() {
                    self.notify("Não há música para tocar no que você abriu");
                }
                if !found.tracks.is_empty() {
                    self.play(found.tracks, 0);
                }
            }
        }
    }

    /// Everything that happens whether or not the window is visible.
    fn tick(&mut self, ctx: &Context) {
        if let Some(rx) = &self.scan {
            let mut events = Vec::new();
            let ended = loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break false,
                    Err(mpsc::TryRecvError::Disconnected) => break true,
                }
            };
            let mut done = false;
            for event in events {
                match event {
                    ScanEvent::Progress(n) => self.scanned = n,
                    ScanEvent::Done { tracks, unreadable } => {
                        done = true;
                        self.finish_scan(tracks, unreadable);
                    }
                }
            }
            // The thread crashed.
            if ended && !done {
                self.scan_failed();
            }
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if self.served != self.servers.version() {
            self.join_servers();
        }
        if let Some(rx) = &self.picked {
            match rx.try_recv() {
                Ok(folder) => {
                    self.picked = None;
                    if let Some(f) = folder {
                        self.add_folder(f);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.picked = None,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(150));
                }
            }
        }
        self.poll_profile(ctx);
        self.poll_room(ctx);
        self.open_paths(ctx);
        // Here rather than with the toast: a minimized window draws nothing.
        if (self.undo.as_ref()).is_some_and(|u| u.1.elapsed() > UNDO_TIME) {
            self.end_undo();
        }
        if self.desks.iter().any(Desk::busy) {
            self.desks.iter_mut().for_each(|d| {
                d.update();
            });
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(error) = self.player.take_error() {
            crate::log::write(&format!("could not play {error}"));
            self.notify(error);
        }
        if let Some(text) = self.player.update_cast() {
            self.notify(text);
        }
        if self.player.devices() != self.devices_seen {
            self.devices_seen = self.player.devices();
            self.look_at_devices();
        }
        self.follow_own_equalizer();
        let started = self.player.started();
        if started != self.started {
            self.started = started;
            if let Some(e) = self.player.current() {
                let id = e.track.id.clone();
                self.settings.history.retain(|p| *p != id);
                self.settings.history.insert(0, id);
                self.settings.history.truncate(200);
                self.changed();
            }
        }
        self.save_listens();
        if self.sounds.update() {
            self.save_sounds();
        }
        if self.levels.update() {
            self.save_levels();
        }
        if self.dynamics.update() {
            self.save_dynamics();
        }
        if self.origins.update(&self.lib) {
            self.save_origins();
        }
        self.send_levels();
        if let Some(text) = self.verifier.update(&self.lib) {
            self.notify(text);
        }
        self.save_verified();
        crate::organize::tick(self, ctx);
        self.follow_twins(ctx);
        self.follow_converter(ctx);
        if let Some(text) = crate::sleep::tick(self, ctx) {
            self.notify(text);
        }
        self.keep_playing();
        self.follow_ending();
        self.update_media();
        self.update_taskbar();
        self.follow_effect(ctx);
        crate::hotkeys::tick(self, ctx);
        crate::game::tick(self);
        if crate::remote::tick(self, ctx) {
            self.changed();
        }
        let (save, toast) = crate::discord::tick(self, ctx);
        if save {
            self.changed();
        }
        if let Some(text) = toast {
            self.notify(text);
        }
        self.tick_social(ctx);
        // On every pause, and now and then while playing, in case the PC turns off.
        let (checked, was_playing) = self.queue_checked;
        if was_playing != self.player.is_playing() || checked.elapsed() > Duration::from_secs(15) {
            self.save_queue();
        }
        if self
            .dirty
            .is_some_and(|t| t.elapsed() > Duration::from_secs(2))
        {
            self.save();
        }
        if self.library_unsaved {
            self.save_library();
        }
        if !self.failing.is_empty() {
            ctx.request_repaint_after(RETRY);
        }
        if self.player.is_playing() {
            // Nobody sees the clock of a minimized window.
            let hidden = ctx.input(|i| i.viewport().minimized == Some(true));
            let pause = if hidden { 1000 } else { 250 };
            ctx.request_repaint_after(Duration::from_millis(pause));
        } else if (self.dirty.is_some() && !self.waiting(SETTINGS))
            || self.toast.is_some()
            || self.undo.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn update_media(&mut self) {
        let Some(media) = &mut self.media else { return };
        for event in media.events.try_iter().collect::<Vec<_>>() {
            let playing = self.player.is_playing();
            match event {
                MediaControlEvent::Toggle => self.player.toggle(),
                MediaControlEvent::Play if !playing => self.player.toggle(),
                MediaControlEvent::Pause | MediaControlEvent::Stop => self.player.pause(),
                MediaControlEvent::Next => self.player.next(),
                MediaControlEvent::Previous => self.player.previous(),
                MediaControlEvent::SetPosition(MediaPosition(p)) => {
                    self.player.seek(p.as_secs_f64());
                }
                _ => {}
            }
        }
        let playing = self.player.is_playing();
        let current = self.player.current();
        let key = current.as_ref().map(|e| (e.uid, playing));
        if key == media.shown {
            return;
        }
        let new_track = key.map(|k| k.0) != media.shown.map(|k| k.0);
        media.shown = key;
        let Some(entry) = current else {
            let _ = media.controls.set_playback(MediaPlayback::Stopped);
            return;
        };
        if new_track {
            let t = &entry.track;
            let _ = media.controls.set_metadata(MediaMetadata {
                title: Some(&t.title),
                artist: Some(&t.artist),
                album: Some(&t.album),
                cover_url: None,
                duration: Some(Duration::from_secs_f64(t.seconds.max(0.0))),
            });
        }
        let at = Duration::from_secs_f64(self.player.position().max(0.0));
        let progress = Some(MediaPosition(at));
        let _ = media.controls.set_playback(if playing {
            MediaPlayback::Playing { progress }
        } else {
            MediaPlayback::Paused { progress }
        });
    }

    /// The buttons under the window's preview on the taskbar, like the media keys.
    fn update_taskbar(&mut self) {
        use crate::taskbar::Button;
        for button in self.taskbar.pressed() {
            match button {
                Button::Previous => self.player.previous(),
                Button::Toggle => self.player.toggle(),
                Button::Next => self.player.next(),
            }
        }
        let (playing, queue) = (self.player.is_playing(), self.player.has_queue());
        self.taskbar.show(playing, queue);
    }

    fn go(&mut self, view: View) {
        let search = std::mem::take(&mut self.search);
        if view != self.view || !search.trim().is_empty() {
            let old = std::mem::replace(&mut self.view, view);
            self.back.push((old, search));
            if self.back.len() > 50 {
                self.back.remove(0);
            }
        }
    }

    /// Leaves the search first, then goes to the page before, with its search.
    fn go_back(&mut self) {
        if !self.search.is_empty() {
            self.search.clear();
        } else if let Some((view, search)) = self.back.pop() {
            self.view = view;
            self.search = search;
        }
    }

    /// Playlists are known by their place in the list. When one comes or goes, the pages that show
    /// the others follow them.
    fn renumber_playlists(&mut self, new: impl Fn(usize) -> Option<usize>) {
        let place = |v: &View| match v {
            View::Playlist(p) => new(*p).map(View::Playlist),
            other => Some(other.clone()),
        };
        let back = std::mem::take(&mut self.back);
        self.back = (back.into_iter())
            .filter_map(|(v, s)| Some((place(&v)?, s)))
            .collect();
        self.view = place(&self.view).unwrap_or(View::Home);
    }

    /// The same for the rules of the listener.
    fn renumber_rules(&mut self, new: impl Fn(usize) -> Option<usize>) {
        let place = |v: View| match v {
            View::Own(i) => new(i).map(View::Own),
            other => Some(other),
        };
        let back = std::mem::take(&mut self.back);
        self.back = (back.into_iter())
            .filter_map(|(v, s)| Some((place(v)?, s)))
            .collect();
        self.view = place(self.view.clone()).unwrap_or(View::Smart(None));
        self.rules = Default::default();
    }

    fn delete_rule(&mut self, i: usize) {
        if i >= self.settings.rules.len() {
            return;
        }
        let rule = self.settings.rules.remove(i);
        self.renumber_rules(|r| match r.cmp(&i) {
            std::cmp::Ordering::Less => Some(r),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(r - 1),
        });
        self.changed();
        let text = format!("Playlist “{}” excluída", rule.name);
        self.offer_undo(text, Undo::Rule(i, rule));
    }

    /// The playlists after the phone changed some. `origins` has the place each one had before.
    pub fn replace_playlists(&mut self, new: Vec<Playlist>, origins: &[Option<usize>]) {
        let stay = new.len() == self.settings.playlists.len()
            && (origins.iter().enumerate()).all(|(i, from)| *from == Some(i));
        self.settings.playlists = new;
        // These know their playlist and the tracks in it by place.
        if matches!(
            &self.undo,
            Some((_, _, Undo::Playlist(..) | Undo::PlaylistTrack(..)))
        ) {
            self.undo = None;
        }
        if stay {
            return;
        }
        self.renumber_playlists(|p| origins.iter().position(|from| *from == Some(p)));
        if matches!(
            self.dialog,
            Some(Dialog::RenamePlaylist { .. } | Dialog::DeletePlaylist(_))
        ) {
            self.dialog = None;
        }
    }

    fn delete_playlist(&mut self, i: usize) {
        if i >= self.settings.playlists.len() {
            return;
        }
        let open = self.view == View::Playlist(i);
        let playlist = self.settings.playlists.remove(i);
        self.renumber_playlists(|p| match p.cmp(&i) {
            std::cmp::Ordering::Less => Some(p),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(p - 1),
        });
        self.changed();
        let text = format!("Playlist “{}” excluída", playlist.name);
        self.offer_undo(text, Undo::Playlist(i, playlist, open));
    }

    fn empty_queue(&mut self) {
        let (before, stop_after) = (self.player.entries(), self.stop_after);
        self.player.clear_queue();
        self.stop_after = self.player.current().map(|e| e.uid);
        if self.player.entries().len() < before.len() {
            self.offer_undo("Fila esvaziada", Undo::Queue(before, stop_after));
        }
    }

    fn remove_from_queue(&mut self, uid: u64) {
        let before = self.player.entries();
        self.player.remove(uid);
        if self.player.entries().len() < before.len() {
            let undo = Undo::Queue(before, self.stop_after);
            self.offer_undo("Removida da fila", undo);
        }
    }

    /// Shows a toast with "Desfazer". Only the last change can be undone.
    fn offer_undo(&mut self, text: impl Into<String>, undo: Undo) {
        self.end_undo();
        self.undo = Some((text.into(), Instant::now(), undo));
    }

    /// The chance to undo is over.
    fn end_undo(&mut self) {
        if let Some((_, _, Undo::Folder(..))) = self.undo.take() {
            self.start_scan();
        }
    }

    /// Replaces the queue, from whatever asked: a queue that was replaced is not brought back into
    /// the new one.
    pub fn play(&mut self, tracks: Vec<Arc<Track>>, start: usize) {
        if let Some((_, _, Undo::Queue(..))) = self.undo {
            self.undo = None;
        }
        self.player.play(tracks, start);
    }

    /// Goes on with a queue that the phone was playing. See [`Player::take_over`].
    pub fn take_over(&mut self, saved: &SavedQueue, play: bool) {
        let lib = self.lib.clone();
        let taken = (self.player).take_over(saved, |id| lib.track(id).cloned(), play);
        if taken && let Some((_, _, Undo::Queue(..))) = self.undo {
            self.undo = None;
        }
    }

    fn undo(&mut self) {
        let Some((_, _, undo)) = self.undo.take() else {
            return;
        };
        match undo {
            Undo::Queue(before, stop_after) => {
                self.player.put_back(&before);
                self.stop_after = stop_after;
            }
            Undo::PlaylistTrack(i, at, id) => {
                if let Some(p) = self.settings.playlists.get_mut(i) {
                    p.tracks.insert(at.min(p.tracks.len()), id);
                    self.changed();
                }
            }
            Undo::Playlist(i, playlist, open) => {
                let i = i.min(self.settings.playlists.len());
                self.settings.playlists.insert(i, playlist);
                self.renumber_playlists(|p| Some(if p >= i { p + 1 } else { p }));
                if open {
                    self.go(View::Playlist(i));
                }
                self.changed();
            }
            Undo::Rule(i, rule) => {
                let i = i.min(self.settings.rules.len());
                self.settings.rules.insert(i, rule);
                self.renumber_rules(|r| Some(if r >= i { r + 1 } else { r }));
                self.go(View::Own(i));
                self.changed();
            }
            Undo::Folder(i, folder) => {
                if !self.settings.folders.contains(&folder) {
                    let i = i.min(self.settings.folders.len());
                    self.settings.folders.insert(i, folder);
                    self.changed();
                    // A scan meanwhile may have taken its music out.
                    self.start_scan();
                }
            }
        }
    }

    fn cast_to(&mut self, device: crate::cast::Device, ctx: &Context) {
        if self.player.casting().is_some_and(|d| d.id == device.id) {
            return;
        }
        if self.cast_media.is_none() {
            let folder = std::env::temp_dir().join("sixhz-cast");
            match crate::cast_media::MediaServer::start(self.sources.clone(), folder) {
                Ok(server) => self.cast_media = Some(server),
                Err(e) => {
                    crate::log::write(&format!("could not serve music to speakers: {e}"));
                    return self.notify("Não foi possível preparar a música para a caixa.");
                }
            }
        }
        let Some(media) = self.cast_media.clone() else {
            return;
        };
        let ctx = ctx.clone();
        let volume = self.player.local_volume();
        let cast = crate::cast::Cast::connect(device, media, volume, move || ctx.request_repaint());
        self.player.cast_to(cast);
    }

    fn set_volume(&mut self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        if volume != self.player.volume() {
            self.player.set_volume(volume);
            self.changed();
        }
    }

    /// Each step is 5%.
    fn step_volume(&mut self, steps: f32) {
        let volume = self.player.volume() + steps * 0.05;
        self.set_volume((volume * 20.0).round() / 20.0);
    }

    fn toggle_mute(&mut self) {
        let volume = self.player.volume();
        if volume == 0.0 {
            let (of, before) = self.before_mute.clone();
            let now = self.player.on_asio();
            // That of another output would be too loud for a DAC without any other volume.
            let most = if now.is_some() && now != of {
                output::FIRST_DIRECT
            } else {
                1.0
            };
            self.set_volume(before.min(most));
        } else {
            self.before_mute = (self.player.on_asio(), volume);
            self.set_volume(0.0);
        }
    }

    /// Forward or back in the track, short of its very end.
    fn skip_seconds(&mut self, seconds: f64) {
        let Some(entry) = self.player.current() else {
            return;
        };
        let at = self.player.position();
        let end = (entry.track.seconds - 1.0).max(at);
        let to = (at + seconds).clamp(0.0, end);
        if to != at {
            self.player.seek(to);
        }
    }

    fn follow_window(&mut self, frame: &eframe::Frame) {
        // The full window is kept as it was, to go back to.
        if self.mini.on {
            return self.follow_mini(frame);
        }
        let place = self.settings.window.follow(frame);
        if place != self.settings.window {
            self.settings.window = place;
            self.changed();
        }
    }

    fn run_actions(&mut self, ctx: &Context) {
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Go(view) => self.go(view),
                Action::Vibe(id) => {
                    self.vibe.choose(id);
                    self.go(View::Vibe);
                }
                Action::Details(track) => self.open_details(ctx, track),
                Action::Card(track) => self.open_card(ctx, track),
                Action::Rip(title, tracks) => {
                    let check = crate::rip::Check::start(ctx, self.sources(), &title, &tracks);
                    self.rip = Some(check);
                }
                Action::Spectrum(track) => {
                    self.spectrum = Some(crate::spectrum::Look::open(ctx, self.sources(), track));
                }
                Action::Convert(tracks) => self.open_converter(tracks),
                Action::Back => self.go_back(),
                Action::Play(tracks, start) => self.play(tracks, start),
                Action::PlayInOrder(tracks, start) => {
                    self.player.set_shuffle(false);
                    self.play(tracks, start);
                }
                Action::PlayShuffled(tracks) => {
                    if !tracks.is_empty() {
                        let start = now() as usize % tracks.len();
                        self.player.set_shuffle(true);
                        self.play(tracks, start);
                    }
                }
                Action::PlayNext(tracks) => {
                    self.player.play_next(tracks);
                    self.notify("Vai tocar em seguida");
                }
                Action::Enqueue(tracks) => {
                    self.player.enqueue(tracks);
                    self.notify("Adicionado à fila");
                }
                Action::ToggleFavorite(id) => {
                    match self.settings.favorites.iter().position(|p| *p == id) {
                        Some(i) => drop(self.settings.favorites.remove(i)),
                        None => self.settings.favorites.insert(0, id),
                    }
                    self.changed();
                }
                Action::Rate(id, stars) => {
                    match stars {
                        0 => drop(self.settings.ratings.remove(&id)),
                        _ => drop(self.settings.ratings.insert(id, stars)),
                    }
                    self.changed();
                }
                Action::AddToPlaylist(i, ids) => {
                    if let Some(p) = self.settings.playlists.get_mut(i) {
                        p.tracks.extend(ids);
                        let text = format!("Adicionado a “{}”", p.name);
                        self.notify(text);
                        self.changed();
                    }
                }
                Action::AskNewPlaylist(tracks) => {
                    let name = String::new();
                    self.dialog = Some(Dialog::NewPlaylist { name, tracks });
                }
                Action::RemoveFromPlaylist(i, at) => {
                    if let Some(p) = self.settings.playlists.get_mut(i)
                        && at < p.tracks.len()
                    {
                        let id = p.tracks.remove(at);
                        let text = format!("Removida de “{}”", p.name);
                        self.changed();
                        self.offer_undo(text, Undo::PlaylistTrack(i, at, id));
                    }
                }
                Action::MoveInPlaylist(i, from, to) => {
                    if let Some(p) = self.settings.playlists.get_mut(i)
                        && from < p.tracks.len()
                    {
                        let id = p.tracks.remove(from);
                        p.tracks.insert(to.min(p.tracks.len()), id);
                        self.changed();
                    }
                }
                Action::AskRenamePlaylist(i) => {
                    if let Some(p) = self.settings.playlists.get(i) {
                        let name = p.name.clone();
                        self.dialog = Some(Dialog::RenamePlaylist { name, at: i });
                    }
                }
                Action::DeleteRule(i) => self.delete_rule(i),
                Action::AskDeletePlaylist(i) => self.dialog = Some(Dialog::DeletePlaylist(i)),
                Action::PickFolder => {
                    let (tx, rx) = mpsc::channel();
                    self.picked = Some(rx);
                    // The dialog blocks, so it gets its own thread and playback goes on.
                    std::thread::spawn(move || {
                        let folder = rfd::FileDialog::new()
                            .set_title("Escolha a pasta das suas músicas")
                            .pick_folder();
                        let _ = tx.send(folder);
                    });
                }
                Action::RemoveFolder(i) => {
                    if i < self.settings.folders.len() {
                        let folder = self.settings.folders.remove(i);
                        self.changed();
                        let undo = Undo::Folder(i, folder);
                        self.offer_undo("Pasta tirada da biblioteca", undo);
                    }
                }
                Action::Rescan => {
                    self.asked.get_or_insert((0, 0));
                    // An image beside the music may have changed, which the scan does not see.
                    self.covers.clear();
                    self.remote.forget_covers();
                    self.start_scan();
                }
                Action::Verify(true) => self.verifier.start(ctx, &self.lib),
                Action::Verify(false) => self.verifier.cancel(),
                Action::SetOutput(device, exclusive) => {
                    self.player.stop_cast();
                    (self.settings.device, self.settings.exclusive) = (device, exclusive);
                    let (device, exclusive) = self.settings.output();
                    self.player.set_output(device, exclusive);
                    self.expect_output();
                    self.changed();
                }
                Action::SetLimit(id, percent) => self.set_limit(id, percent),
                Action::SetBasic(basic) => self.set_basic(basic, ctx),
                Action::SetDsd(way, level) => {
                    (self.settings.dsd, self.settings.dsd_level) = (way, level);
                    self.player.set_dsd(dsd_way(&self.settings), level);
                    self.changed();
                }
                Action::SetOutRate(rate) => {
                    (self.settings.out_rate, self.settings.upsampling) = (rate, None);
                    self.player.set_out_rate(self.settings.aim());
                    self.changed();
                }
                Action::SetUpsampling(most) => {
                    (self.settings.out_rate, self.settings.upsampling) = (None, most);
                    self.player.set_out_rate(self.settings.aim());
                    self.changed();
                }
                Action::Cast(device) => self.cast_to(*device, ctx),
                Action::RefreshDevices => {
                    self.look_at_devices();
                    if !self.settings.basic {
                        self.speakers.look(ctx, true);
                    }
                }
                Action::SetAtEnd(ending) => {
                    self.settings.at_end = Some(ending);
                    self.changed();
                }
                Action::SetCrossfade(seconds) => {
                    self.settings.crossfade = seconds;
                    self.player.set_crossfade(self.crossfade());
                    self.changed();
                }
                Action::SetMeter(on) => {
                    self.settings.meter = on;
                    self.changed();
                }
                Action::SetOnlineAbout(on) => {
                    self.settings.online_about = on;
                    self.changed();
                }
                Action::SetOnlineLyrics(on) => {
                    self.settings.online_lyrics = on;
                    self.changed();
                }
                Action::SetLeveling(mode) => {
                    self.settings.leveling = mode;
                    self.changed();
                    self.follow_levels();
                    self.levels_sent = 0;
                }
                Action::SetTheme(id) => {
                    crate::theme::choose(id);
                    install_theme(ctx);
                    self.settings.theme = id.to_string();
                    self.changed();
                }
                Action::SetZoom(zoom) => {
                    self.settings.zoom = sane_zoom(zoom);
                    ctx.set_zoom_factor(self.settings.zoom);
                    self.changed();
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &Context) {
        if crate::hotkeys::capture(self, ctx) {
            return;
        }
        self.zoom_keys(ctx);
        // The mini player shows no dialog, so none may hold the keys.
        if self.dialog.is_some() && !self.mini.on {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::unique("search")));
        }
        let typing = ctx.text_edit_focused();
        let back = ctx.input_mut(|i| {
            let keys = !typing
                && (i.consume_key(Modifiers::ALT, Key::ArrowLeft)
                    || i.consume_key(Modifiers::NONE, Key::BrowserBack));
            keys || i.pointer.button_pressed(egui::PointerButton::Extra1)
        });
        if back {
            self.actions.push(Action::Back);
        }
        if typing {
            return;
        }
        let count = |key, modifiers| ctx.input_mut(|i| i.count_and_consume_key(modifiers, key));
        if count(Key::F1, Modifiers::NONE) > 0 {
            self.dialog = Some(Dialog::Shortcuts);
        }
        // Before Ctrl + M, which would take Ctrl + Shift + M too.
        if count(Key::M, Modifiers::COMMAND | Modifiers::SHIFT) > 0 {
            self.mini.toggle = true;
        }
        if count(Key::M, Modifiers::COMMAND) > 0 {
            self.toggle_mute();
        }
        let louder = count(Key::ArrowUp, Modifiers::COMMAND) as f32;
        let softer = count(Key::ArrowDown, Modifiers::COMMAND) as f32;
        if louder != softer {
            self.step_volume(louder - softer);
        }
        if count(Key::ArrowRight, Modifiers::COMMAND) > 0 {
            self.player.next();
        }
        if count(Key::ArrowLeft, Modifiers::COMMAND) > 0 {
            self.player.previous();
        }
        let ahead = count(Key::ArrowRight, Modifiers::SHIFT) as f64;
        let behind = count(Key::ArrowLeft, Modifiers::SHIFT) as f64;
        if ahead != behind {
            self.skip_seconds((ahead - behind) * 10.0);
        }
        // A focused button or slider takes the space bar itself.
        if !ctx.egui_wants_keyboard_input() && count(Key::Space, Modifiers::NONE) > 0 {
            self.player.toggle();
        }
    }

    /// Ctrl + plus, minus and zero, as in a browser.
    fn zoom_keys(&mut self, ctx: &Context) {
        use egui::gui_zoom::kb_shortcuts::{ZOOM_IN, ZOOM_IN_SECONDARY, ZOOM_OUT, ZOOM_RESET};
        let zoom = self.settings.zoom;
        let wanted = ctx.input_mut(|i| {
            if i.consume_shortcut(&ZOOM_RESET) {
                Some(1.0)
            } else if i.consume_shortcut(&ZOOM_IN) || i.consume_shortcut(&ZOOM_IN_SECONDARY) {
                Some(zoom + 0.1)
            } else if i.consume_shortcut(&ZOOM_OUT) {
                Some(zoom - 0.1)
            } else {
                None
            }
        });
        if let Some(zoom) = wanted {
            self.actions
                .push(Action::SetZoom((zoom * 10.0).round() / 10.0));
        }
    }

    pub fn cover(&mut self, ui: &Ui, rect: Rect, radius: f32, key: &TrackId, title: &str) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        match self.covers.get(key) {
            Some(texture) => egui::Image::new(&texture)
                .corner_radius(radius as u8)
                .paint_at(ui, rect),
            None => blank_cover(ui.painter(), rect, radius, title),
        }
    }

    /// The cover of the album the track is on.
    pub fn track_cover(&mut self, ui: &Ui, rect: Rect, radius: f32, track: &Track) {
        let lib = self.lib.clone();
        let album = lib.album_of(&track.id).map(|i| &lib.albums[i]);
        let key = album.map_or(&track.id, |a| a.cover_key());
        self.cover(ui, rect, radius, key, &track.album);
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(18.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        logo(
            ui.painter(),
            pos2(rect.left() + 24.0, rect.center().y),
            28.0,
        );
        let at = pos2(rect.left() + 48.0, rect.center().y);
        let six = ui
            .painter()
            .text(at, Align2::LEFT_CENTER, "six", bold(22.0), theme().text);
        ui.painter().text(
            six.right_center(),
            Align2::LEFT_CENTER,
            "hz",
            bold(22.0),
            theme().accent,
        );
        ui.add_space(14.0);

        ui.spacing_mut().item_spacing.y = 2.0;
        for (view, symbol, label) in [
            (View::Home, icon::HOME, "Início"),
            (View::Albums, icon::ALBUM, "Álbuns"),
            (View::Artists, icon::ARTIST, "Artistas"),
            (View::Tracks, icon::TRACK, "Faixas"),
            (View::Favorites, icon::HEART, "Favoritas"),
            (View::Vibe, icon::VIBE, "Mesma vibe"),
            (View::Recap, icon::CHART, "Retrospectiva"),
        ] {
            if self.settings.basic && view.is_advanced() {
                continue;
            }
            self.nav_item(ui, view, symbol, label);
        }

        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(
                RichText::new("Playlists")
                    .font(bold(13.0))
                    .color(theme().muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::ADD, 12.0, theme().muted, "Nova playlist").clicked() {
                    self.actions.push(Action::AskNewPlaylist(Vec::new()));
                }
            });
        });
        let below = if self.settings.basic { 56.0 } else { 94.0 };
        let room = (ui.available_height() - below).max(0.0);
        egui::ScrollArea::vertical()
            .id_salt("playlists")
            .max_height(room)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.nav_item(ui, View::Smart(None), icon::REFRESH, "Automáticas");
                let rules = match self.settings.basic {
                    true => 0,
                    false => self.settings.rules.len(),
                };
                for i in 0..rules {
                    let name = self.settings.rules[i].name.clone();
                    self.nav_item(ui, View::Own(i), icon::REFRESH, &name);
                }
                for i in 0..self.settings.playlists.len() {
                    let name = self.settings.playlists[i].name.clone();
                    let response = self.nav_item(ui, View::Playlist(i), icon::PLAYLIST, &name);
                    response.context_menu(|ui| self.playlist_menu(ui, i));
                }
            });
        ui.add_space(8.0);
        if !self.settings.basic {
            self.nav_item(ui, View::Streaming, icon::CLOUD, "Streaming");
        }
        self.nav_item(ui, View::Settings, icon::SETTINGS, "Ajustes");
    }

    fn playlist_menu(&mut self, ui: &mut Ui, i: usize) {
        let lib = &self.lib;
        let ids = &self.settings.playlists[i].tracks;
        let tracks: Vec<_> = ids.iter().filter_map(|id| lib.track(id).cloned()).collect();
        let mut chosen = None;
        let play = ui.add_enabled(!tracks.is_empty(), egui::Button::new("Tocar"));
        if play.clicked() {
            chosen = Some(Action::Play(tracks, 0));
        }
        if ui.button("Renomear").clicked() {
            chosen = Some(Action::AskRenamePlaylist(i));
        }
        if ui.button("Excluir").clicked() {
            chosen = Some(Action::AskDeletePlaylist(i));
        }
        if let Some(action) = chosen {
            self.actions.push(action);
            ui.close();
        }
    }

    fn nav_item(&mut self, ui: &mut Ui, view: View, symbol: &str, label: &str) -> egui::Response {
        let size = vec2(ui.available_width(), 36.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let selected = self.view == view && self.search.is_empty();
        if selected || response.hovered() || response.has_focus() {
            let fill = if selected {
                theme().surface
            } else {
                theme().surface.gamma_multiply(0.6)
            };
            ui.painter().rect_filled(rect, 6.0, fill);
        }
        let ink = if selected || response.hovered() {
            theme().text
        } else {
            theme().muted
        };
        let symbol_ink = if selected { theme().accent } else { ink };
        let y = rect.center().y;
        ui.painter().text(
            pos2(rect.left() + 22.0, y),
            Align2::CENTER_CENTER,
            symbol,
            glyph(15.0),
            symbol_ink,
        );
        let font = if selected { bold(14.0) } else { body(14.0) };
        let at = pos2(rect.left() + 44.0, y - 10.0);
        line(ui.painter(), at, rect.width() - 52.0, label, font, ink);
        let response = as_button(ui, response, label);
        if response.clicked() {
            self.actions.push(Action::Go(view));
        }
        response
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let can_go_back = !self.back.is_empty() || !self.search.is_empty();
            ui.add_enabled_ui(can_go_back, |ui| {
                if icon_button(ui, icon::BACK, 14.0, theme().muted, "Voltar").clicked() {
                    self.actions.push(Action::Back);
                }
            });
            let width = (ui.available_width() - 260.0).clamp(160.0, 420.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width + 50.0, 36.0), Sense::hover());
            ui.painter().rect_filled(rect, 18.0, theme().surface);
            ui.painter().text(
                pos2(rect.left() + 20.0, rect.center().y),
                Align2::CENTER_CENTER,
                icon::SEARCH,
                glyph(13.0),
                theme().muted,
            );
            let clear = !self.search.is_empty();
            let field = Rect::from_min_max(
                pos2(rect.left() + 36.0, rect.center().y - 11.0),
                pos2(
                    rect.right() - if clear { 40.0 } else { 14.0 },
                    rect.center().y + 11.0,
                ),
            );
            let edit = TextEdit::singleline(&mut self.search)
                .id(egui::Id::unique("search"))
                .hint_text("Buscar álbuns, artistas e faixas")
                .desired_width(field.width())
                .margin(egui::Margin::symmetric(0, 1))
                .frame(egui::Frame::NONE);
            let response = ui.place(field, edit);
            if response.has_focus() {
                let ring = egui::Stroke::new(1.0, theme().muted);
                ui.painter()
                    .rect_stroke(rect, 18.0, ring, egui::StrokeKind::Inside);
            }
            // egui lets go of the field before the frame, so Escape shows as the focus lost.
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                self.search.clear();
            }
            if clear {
                let at = Rect::from_center_size(
                    rect.right_center() - vec2(22.0, 0.0),
                    Vec2::splat(28.0),
                );
                let button = ui.interact(at, response.id.with("clear"), Sense::click());
                paint_icon_button(ui, at, &button, icon::CLOSE, 10.0, theme().muted);
                let label = "Limpar busca";
                if as_button(ui, button, label).on_hover_text(label).clicked() {
                    self.search.clear();
                    response.request_focus();
                }
            }
            if self.scanning() {
                ui.add_space(8.0);
                ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                let text = format!("Lendo suas músicas: {}", self.scanned);
                ui.label(RichText::new(text).color(theme().muted).size(12.5));
            }
        });
    }

    fn player_bar(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        ui.painter().hline(
            full.x_range(),
            full.top(),
            egui::Stroke::new(1.0, theme().line),
        );
        let side = (full.width() * 0.3).clamp(200.0, 380.0);
        let inner = full.shrink2(vec2(18.0, 10.0));
        // The output side holds the most, so it takes what the transport can spare.
        let transport = (full.width() * 0.275).max(240.0);
        let output = (inner.width() - side - transport - 24.0).clamp(side, 470.0);
        let left = Rect::from_min_size(inner.min, vec2(side, inner.height()));
        let right = Rect::from_min_max(pos2(inner.right() - output, inner.top()), inner.max);
        let middle = Rect::from_min_max(
            pos2(left.right() + 12.0, inner.top()),
            pos2(right.left() - 12.0, inner.bottom()),
        );
        let current = self.player.current();

        let mut ui_left = ui.new_child(egui::UiBuilder::new().max_rect(left).id_salt("now"));
        if let Some(entry) = &current {
            self.now_playing(&mut ui_left, &entry.track);
        }

        let layout = Layout::top_down(Align::Center);
        let builder = egui::UiBuilder::new().max_rect(middle).layout(layout);
        let mut ui_mid = ui.new_child(builder.id_salt("transport"));
        ui_mid.spacing_mut().item_spacing.y = 2.0;
        self.transport(&mut ui_mid, middle, current.as_ref().map(|e| &*e.track));

        let layout = Layout::right_to_left(Align::Center);
        let builder = egui::UiBuilder::new().max_rect(right).layout(layout);
        let mut ui_right = ui.new_child(builder.id_salt("output"));
        self.output_side(&mut ui_right);
    }

    fn now_playing(&mut self, ui: &mut Ui, track: &Arc<Track>) {
        let area = ui.max_rect();
        let cover = Rect::from_min_size(area.min, Vec2::splat(area.height()));
        self.track_cover(ui, cover, 4.0, track);
        let in_album = self.lib.album_of(&track.id).is_some();
        let open = ui.interact(cover, ui.scope_id().with("cover"), Sense::click());
        let open = as_button(ui, open, "Abrir o álbum");
        if open.clicked() && in_album {
            self.actions.push(Action::Go(View::Album(track.id.clone())));
        }
        open.context_menu(|ui| self.menu(ui, std::slice::from_ref(track), None));
        let x = cover.right() + 12.0;
        // In a small window the name of the track needs the room more.
        let basic = self.settings.basic;
        let room = area.width() > 290.0 && in_album && !basic;
        // The heart, the lyrics and maybe the vibe are on the right, 34 points each.
        let buttons = match (basic, room) {
            (true, _) => 40.0,
            (_, true) => 108.0,
            (_, false) => 74.0,
        };
        let width = area.right() - x - buttons;
        let y = area.center().y;
        let album = in_album.then(|| {
            let label = format!("{}, abrir o álbum", track.title);
            (label, Action::Go(View::Album(track.id.clone())))
        });
        let place = Rect::from_min_size(pos2(x, y - 21.0), vec2(width, 0.0));
        let style = (bold(14.5), theme().text);
        self.line_to(ui, place, &track.title, style, album);
        let place = place.translate(vec2(0.0, 22.0));
        let lib = self.lib.clone();
        self.artists_line(
            ui,
            place,
            (&track.artist, lib.credits(track)),
            (body(13.0), theme().muted),
            ui.scope_id().with("artists"),
            |name| format!("{name}, abrir o artista"),
        );
        let heart = Rect::from_center_size(pos2(area.right() - 18.0, y), Vec2::splat(34.0));
        self.heart(ui, heart, &track.id);
        if !basic {
            crate::lyrics::button(self, ui, heart.translate(vec2(-34.0, 0.0)));
        }
        if room {
            let rect = heart.translate(vec2(-68.0, 0.0));
            let response = ui.interact(rect, ui.scope_id().with("vibe"), Sense::click());
            let label = "Músicas na mesma vibe";
            paint_icon_button(ui, rect, &response, icon::VIBE, 15.0, theme().muted);
            if as_button(ui, response, label)
                .on_hover_text(label)
                .clicked()
            {
                self.actions.push(Action::Vibe(track.id.clone()));
            }
        }
    }

    /// A [`line`] at the top of `room`, as wide as it, that leads somewhere when `to` is given.
    fn line_to(
        &mut self,
        ui: &Ui,
        room: Rect,
        text: &str,
        (font, ink): (egui::FontId, egui::Color32),
        to: Option<(String, Action)>,
    ) {
        let rect = line(ui.painter(), room.min, room.width(), text, font, ink);
        let Some((label, action)) = to else {
            return;
        };
        let id = ui.scope_id().with(("link", rect.top() as i32));
        if link(ui, rect, id, Sense::click(), ink, &label).clicked() {
            self.actions.push(action);
        }
    }

    pub fn heart(&mut self, ui: &mut Ui, rect: Rect, id: &TrackId) {
        let on = self.settings.favorites.contains(id);
        let response = ui.interact(
            rect,
            ui.scope_id().with(("heart", id, rect.top() as i32)),
            Sense::click(),
        );
        let (symbol, color, label) = if on {
            (icon::HEART_FULL, theme().accent, "Remover das favoritas")
        } else {
            (icon::HEART, theme().muted, "Adicionar às favoritas")
        };
        paint_icon_button(ui, rect, &response, symbol, 15.0, color);
        if as_button(ui, response, label)
            .on_hover_text(label)
            .clicked()
        {
            self.actions.push(Action::ToggleFavorite(id.clone()));
        }
    }

    fn transport(&mut self, ui: &mut Ui, area: Rect, track: Option<&Track>) {
        let playing = self.player.is_playing();
        ui.allocate_ui_with_layout(
            vec2(228.0, 42.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let shuffle = self.player.shuffle();
                let ink = if shuffle {
                    theme().accent
                } else {
                    theme().muted
                };
                let label = if shuffle {
                    "Desligar ordem aleatória"
                } else {
                    "Ordem aleatória"
                };
                if icon_button(ui, icon::SHUFFLE, 14.0, ink, label).clicked() {
                    self.player.set_shuffle(!shuffle);
                }
                if icon_button(ui, icon::PREVIOUS, 15.0, theme().text, "Anterior").clicked() {
                    self.player.previous();
                }
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::click());
                let grow = if response.hovered() { 20.0 } else { 19.0 };
                ui.painter()
                    .circle_filled(rect.center(), grow, theme().text);
                let symbol = if playing { icon::PAUSE } else { icon::PLAY };
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    symbol,
                    glyph(16.0),
                    theme().side,
                );
                // Apart from the button, or it would be lost in it.
                focus_ring(ui, &response, rect.expand(2.0), 22.0);
                let label = if playing { "Pausar" } else { "Tocar" };
                if as_button(ui, response, label)
                    .on_hover_text(label)
                    .clicked()
                {
                    self.player.toggle();
                }
                if icon_button(ui, icon::NEXT, 15.0, theme().text, "Próxima").clicked() {
                    self.player.next();
                }
                let (symbol, ink, label, next) = match self.player.repeat() {
                    Repeat::Off => (icon::REPEAT_ALL, theme().muted, "Repetir tudo", Repeat::All),
                    Repeat::All => (
                        icon::REPEAT_ALL,
                        theme().accent,
                        "Repetir a faixa",
                        Repeat::One,
                    ),
                    Repeat::One => (icon::REPEAT_ONE, theme().accent, "Não repetir", Repeat::Off),
                };
                if icon_button(ui, symbol, 14.0, ink, label).clicked() {
                    self.player.set_repeat(next);
                }
            },
        );

        let total = track.map_or(0.0, |t| t.seconds);
        let width = area.width().min(620.0);
        ui.allocate_ui_with_layout(
            vec2(width, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let at = match self.seeking {
                    Some(s) => s as f64 * total,
                    None => self.player.position(),
                };
                let time = |ui: &mut Ui, text: String, align| {
                    let (rect, _) = ui.allocate_exact_size(vec2(46.0, 20.0), Sense::hover());
                    let at = if align == Align2::RIGHT_CENTER {
                        rect.right_center()
                    } else {
                        rect.left_center()
                    };
                    ui.painter()
                        .text(at, align, text, body(12.0), theme().muted);
                };
                time(ui, clock(at), Align2::RIGHT_CENTER);
                let value = if total > 0.0 {
                    (at / total) as f32
                } else {
                    0.0
                };
                ui.add_enabled_ui(track.is_some(), |ui| {
                    // An arrow key moves five seconds.
                    let step = if total > 0.0 {
                        (5.0 / total) as f32
                    } else {
                        0.0
                    };
                    let label = "Posição na faixa";
                    let (response, moved) = slider(ui, width - 104.0, value, step, label);
                    if let Some(v) = moved {
                        self.seeking = Some(v);
                    }
                    let typed = moved.is_some() && !response.is_pointer_button_down_on();
                    if (response.drag_stopped() || response.clicked() || typed)
                        && let Some(v) = self.seeking.take()
                    {
                        self.player.seek(v as f64 * total);
                    }
                    // Where a click would go.
                    let pointer = ui.ctx().pointer_latest_pos();
                    if let Some(p) = pointer.filter(|_| response.hovered() && total > 0.0) {
                        let v = slider_value(response.rect, p.x);
                        slider_note(ui, &response, v, clock(v as f64 * total));
                    }
                });
                time(ui, clock(total), Align2::LEFT_CENTER);
            },
        );
    }

    fn output_side(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = GAP;
        let basic = self.settings.basic;
        let meter = self.settings.meter && !basic && self.player.casting().is_none();
        let fit = fold(ui.available_width(), meter);
        let volume = self.player.volume();
        let (slider, moved) = slider(ui, fit.slider, volume, 0.05, "Volume");
        if let Some(v) = moved {
            self.set_volume(v);
        }
        let muted = volume == 0.0;
        let (symbol, label) = if muted {
            (icon::MUTE, "Ligar o som")
        } else {
            (icon::VOLUME, "Silenciar")
        };
        let mute = icon_button(ui, symbol, 15.0, theme().muted, label);
        if mute.clicked() {
            self.toggle_mute();
        }
        if fit.shown >= 1 {
            crate::sleep::button(self, ui);
        }
        // The details of the quality show the meter too.
        if fit.meter {
            let reading = self.player.readout().read();
            crate::meter::compact(ui, reading);
        }
        if slider.hovered() || mute.hovered() {
            let notches = ui.input(wheel_notches);
            if notches != 0.0 {
                let volume = self.player.volume() + notches * 0.05;
                self.set_volume((volume * 100.0).round() / 100.0);
            }
        }
        if slider.hovered() || slider.dragged() || slider.has_focus() || mute.hovered() {
            let volume = self.player.volume();
            let text = format!("{:.0}%", volume * 100.0);
            slider_note(ui, &slider, volume, text);
        }
        let ink = if self.show_queue {
            theme().accent
        } else {
            theme().muted
        };
        if icon_button(ui, icon::QUEUE, 15.0, ink, "Fila").clicked() {
            self.show_queue = !self.show_queue;
            self.queue_jump = self.show_queue;
        }
        if fit.shown >= 3
            && icon_button(ui, icon::MINI, 15.0, theme().muted, "Mini player").clicked()
        {
            self.mini.toggle = true;
        }
        let changed =
            self.settings.equalizer.changes_sound() || self.settings.effect.sane().is_on();
        let equalized = !basic && changed;
        if fit.shown >= 2 && !basic {
            let ink = if equalized {
                theme().accent
            } else {
                theme().muted
            };
            if icon_button(ui, icon::EQUALIZER, 15.0, ink, "Equalizador").clicked() {
                self.actions.push(Action::Go(View::Equalizer));
            }
        }
        if fit.shown < 3 {
            let timer = fit.shown < 1 && self.sleep.timer().is_some();
            self.more_controls(ui, fit.shown, timer || fit.shown < 2 && equalized);
        }
        self.quality_badge(ui);
    }

    /// The controls of the output side that a narrow window has no room for. `lit` when one of
    /// them changes what is heard.
    fn more_controls(&mut self, ui: &mut Ui, shown: usize, lit: bool) {
        let ink = if lit { theme().accent } else { theme().muted };
        let response = icon_button(ui, icon::MORE, 15.0, ink, "Mais controles");
        egui::Popup::menu(&response).show(|ui| {
            if ui.button("Mini player").clicked() {
                self.mini.toggle = true;
            }
            if shown < 2 && !self.settings.basic && ui.button("Equalizador").clicked() {
                self.actions.push(Action::Go(View::Equalizer));
            }
            if shown < 1 {
                ui.separator();
                let title = self.sleep.hint(Instant::now());
                crate::sleep::menu(self, ui, &title);
            }
        });
    }

    /// Says what the listener is really getting, and explains it on click.
    fn quality_badge(&mut self, ui: &mut Ui) {
        if let Some(device) = self.player.casting() {
            let (name, browser) = (device.name.clone(), device.is_browser());
            return self.speaker_badge(ui, &name, browser);
        }
        if self.settings.basic {
            return;
        }
        let (Some(path), Some(entry)) = (self.player.path(), self.player.current()) else {
            return;
        };
        let room = ui.available_width() - 6.0;
        if room < 90.0 {
            return;
        }
        let unity = self.player.volume() >= 1.0;
        let equalized = self.settings.equalizer.is_active();
        let crossfeed = match path.source.channels {
            2 => self.settings.equalizer.crossfeed,
            _ => Crossfeed::Off,
        };
        let leveled = self.player.replay_gain();
        let plain = self.settings.leveling == Leveling::Off;
        let extras = self.player.extras();
        let plain = plain && !equalized && !crossfeed.is_on() && extras.is_empty();
        let perfect = path.bit_perfect(unity && plain);
        let (rect, response) = ui.allocate_exact_size(vec2(room.min(158.0), 40.0), Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 6.0, theme().hover);
        }
        let state = if perfect {
            "Bit-perfect"
        } else if path.asio() {
            "ASIO"
        } else if path.exclusive {
            "Modo exclusivo"
        } else {
            "Mixer do Windows"
        };
        let width = rect.width() - 12.0;
        let x = rect.left() + 6.0;
        let mut quality = entry.track.quality();
        let whole = ui
            .painter()
            .layout_no_wrap(quality.clone(), bold(12.5), theme().text);
        if whole.size().x > width {
            quality = short_quality(&entry.track);
        }
        let ink = if entry.track.hi_res() {
            theme().gold
        } else {
            theme().text
        };
        line(
            ui.painter(),
            pos2(x, rect.top() + 3.0),
            width,
            &quality,
            bold(12.5),
            ink,
        );
        let ink = if perfect { theme().gold } else { theme().muted };
        line(
            ui.painter(),
            pos2(x, rect.top() + 20.0),
            width,
            state,
            body(12.0),
            ink,
        );
        focus_ring(ui, &response, rect, 6.0);
        let response = as_button(ui, response, "Detalhes da qualidade");
        egui::Popup::from_toggle_button_response(&response)
            .width(320.0)
            .frame(egui::Frame::popup(ui.style()).inner_margin(14))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(320.0);
                ui.add_space(6.0);
                let chain = output::Chain {
                    source: source_text(&entry.track),
                    lossy: entry.track.bits.is_none(),
                    replay_gain: leveled,
                    equalized,
                    crossfeed,
                    // The same cube as the player applies.
                    gain: f64::from(self.player.volume()).powi(3),
                    cast: None,
                    wireless: None,
                    extras,
                    shaping: self.player.shaping(),
                };
                signal_chain(ui, Some(&path), &chain);
                let readout = self.player.readout();
                let (reading, clips) = (readout.read(), readout.clips(entry.uid));
                crate::meter::panel(ui, reading, clips);
                ui.add_space(6.0);
                if let Some(why) = &path.fallback {
                    let text = format!("Modo exclusivo indisponível: {why}.");
                    ui.add(
                        egui::Label::new(RichText::new(text).color(theme().accent).size(13.0))
                            .wrap(),
                    );
                } else if !path.exclusive {
                    let text =
                        "Ligue o modo exclusivo nos Ajustes para enviar o áudio sem conversão.";
                    ui.add(
                        egui::Label::new(RichText::new(text).color(theme().muted).size(13.0))
                            .wrap(),
                    );
                }
            });
    }

    /// Where the quality goes: the speaker or the browser that plays, and a way back to this PC.
    fn speaker_badge(&mut self, ui: &mut Ui, name: &str, browser: bool) {
        let room = ui.available_width() - 6.0;
        if room < 90.0 {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(vec2(room.min(158.0), 40.0), Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 6.0, theme().hover);
        }
        let (x, width) = (rect.left() + 6.0, rect.width() - 12.0);
        let (top, below, label) = if browser {
            let label = format!("Tocando no {name}");
            (format!("No {name}"), "Pelo navegador", label)
        } else {
            let label = format!("Tocando na caixa {name}");
            (format!("Na caixa {name}"), "Pela rede", label)
        };
        line(
            ui.painter(),
            pos2(x, rect.top() + 3.0),
            width,
            &top,
            bold(12.5),
            theme().accent,
        );
        line(
            ui.painter(),
            pos2(x, rect.top() + 20.0),
            width,
            below,
            body(12.0),
            theme().muted,
        );
        focus_ring(ui, &response, rect, 6.0);
        let response = as_button(ui, response, &label);
        egui::Popup::from_toggle_button_response(&response)
            .width(320.0)
            .frame(egui::Frame::popup(ui.style()).inner_margin(14))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(320.0);
                ui.add_space(6.0);
                if browser {
                    ui.label(RichText::new("Tocando no").color(theme().muted).size(12.0));
                    ui.add(egui::Label::new(RichText::new(name).size(14.0)).wrap());
                } else if let Some(entry) = self.player.current() {
                    let chain = output::Chain {
                        source: source_text(&entry.track),
                        lossy: entry.track.bits.is_none(),
                        replay_gain: None,
                        equalized: false,
                        crossfeed: Crossfeed::Off,
                        gain: 1.0,
                        cast: Some(name.to_string()),
                        wireless: None,
                        extras: Vec::new(),
                        shaping: Default::default(),
                    };
                    signal_chain(ui, None, &chain);
                } else {
                    ui.label(RichText::new("Tocando em").color(theme().muted).size(12.0));
                    ui.add(egui::Label::new(RichText::new(name).size(14.0)).wrap());
                }
                ui.add_space(8.0);
                let text = if browser {
                    "O navegador do aparelho busca as músicas no sixhz pela rede e toca do \
                     jeito dele. Enquanto isso, o equalizador e o bit-perfect não valem, e o \
                     volume é o do aparelho."
                } else {
                    "A caixa busca as músicas no sixhz pela rede e toca do jeito dela. \
                     Enquanto isso, o equalizador e o bit-perfect não valem, e o volume \
                     é o da caixa."
                };
                ui.add(
                    egui::Label::new(RichText::new(text).color(theme().muted).size(13.0)).wrap(),
                );
                ui.add_space(8.0);
                if secondary_button(ui, icon::VOLUME, "Voltar a tocar no PC").clicked() {
                    let (device, exclusive) =
                        (self.settings.device.clone(), self.settings.exclusive);
                    self.actions.push(Action::SetOutput(device, exclusive));
                }
            });
    }

    fn queue_panel(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Fila").font(serif(21.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::CLOSE, 12.0, theme().muted, "Fechar a fila").clicked() {
                    self.show_queue = false;
                }
                if icon_button(ui, icon::DELETE, 14.0, theme().muted, "Esvaziar a fila").clicked() {
                    self.empty_queue();
                }
                if !self.settings.basic
                    && icon_button(ui, icon::PEOPLE, 14.0, theme().muted, "Fila compartilhada")
                        .clicked()
                {
                    self.social.show_party = !self.social.show_party;
                }
            });
        });
        if self.social.show_party && !self.settings.basic {
            crate::social::party_settings(self, ui);
            ui.add_space(10.0);
        }
        ui.add_space(4.0);
        let entries = self.player.entries();
        if entries.is_empty() {
            ui.label(
                RichText::new("Toque um álbum ou uma faixa para montar a fila.")
                    .color(theme().muted),
            );
            return;
        }
        let rows = QueueRows::new(&entries, self.player.current().map(|e| e.uid));
        let mut area = egui::ScrollArea::vertical()
            .id_salt("queue")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.queue_jump)
            && let Some(c) = rows.current
        {
            // Half a row of what played shows that there is more above.
            let peek = if c > 0 { QUEUE_ROW / 2.0 } else { 0.0 };
            let y = rows.top(c) - QUEUE_TITLE - peek;
            area = area.vertical_scroll_offset(y.max(0.0));
        }
        area.show_viewport(ui, |ui, view| {
            let full = rows.top(rows.count);
            let (content, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), full), Sense::hover());
            let row = |i: usize| {
                let top = content.top() + rows.top(i);
                Rect::from_min_size(pos2(content.left(), top), vec2(content.width(), QUEUE_ROW))
            };
            for (i, title) in rows.titles() {
                let at = pos2(
                    content.left() + 10.0,
                    row(i).top() - QUEUE_TITLE / 2.0 + 2.0,
                );
                let ink = theme().muted;
                ui.painter()
                    .text(at, Align2::LEFT_CENTER, title, bold(12.5), ink);
            }
            let first = rows.at(view.top());
            let last = (rows.at(view.bottom()) + 1).min(rows.count);
            for (i, entry) in entries.iter().enumerate().take(last).skip(first) {
                self.queue_row(ui, row(i), entry, i, &rows);
            }
            self.queue_drop(ui, content, &entries, &rows);
        });
    }

    fn queue_row(&mut self, ui: &mut Ui, rect: Rect, entry: &Entry, i: usize, rows: &QueueRows) {
        let now = Some(i) == rows.current;
        let played = rows.current.is_some_and(|c| i < c);
        let id = ui.scope_id().with(("entry", entry.uid));
        let sense = if now {
            Sense::click()
        } else {
            Sense::click_and_drag()
        };
        let response = ui.interact(rect, id, sense);
        if response.drag_started() {
            self.queue_drag = Some(entry.uid);
        }
        let dragged = self.queue_drag == Some(entry.uid);
        let hovered = response.hovered() && self.queue_drag.is_none();
        if now || hovered || dragged || response.has_focus() {
            let fill = if now {
                theme().surface
            } else {
                theme().surface.gamma_multiply(0.6)
            };
            ui.painter().rect_filled(rect, 6.0, fill);
        }
        let close = Rect::from_center_size(
            pos2(rect.right() - 20.0, rect.center().y),
            Vec2::splat(28.0),
        );
        let width = rect.width() - 56.0;
        // What already played stays, quieter.
        let (ink, soft) = if now {
            (theme().accent, theme().muted)
        } else if played {
            (theme().muted, theme().muted.gamma_multiply(0.7))
        } else {
            (theme().text, theme().muted)
        };
        let at = pos2(rect.left() + 10.0, rect.top() + 5.0);
        line(ui.painter(), at, width, &entry.track.title, body(14.0), ink);
        let at = at + vec2(0.0, 19.0);
        // The mark of the "Mesma vibe" page, on what the app added.
        let mark = if entry.auto { 18.0 } else { 0.0 };
        if entry.auto {
            ui.painter().text(
                at + vec2(0.0, 9.0),
                Align2::LEFT_CENTER,
                icon::VIBE,
                glyph(11.0),
                if played { soft } else { theme().accent },
            );
        }
        let lib = self.lib.clone();
        self.artists_line(
            ui,
            Rect::from_min_size(at + vec2(mark, 0.0), vec2(width - mark, 0.0)),
            (&entry.track.artist, lib.credits(&entry.track)),
            (body(12.0), soft),
            id.with("artists"),
            |name| format!("Ir para o artista {name}"),
        );
        let label = format!("Tocar {}", entry.track.title);
        let response = as_button(ui, response, &label);
        if response.clicked() {
            self.player.play_entry(entry.uid);
        }
        response.context_menu(|ui| self.queue_menu(ui, entry, i, rows));
        if !now {
            let r = ui.interact(close, id.with("remove"), Sense::click());
            paint_icon_button(ui, close, &r, icon::CLOSE, 10.0, theme().muted);
            let label = "Remover da fila";
            if as_button(ui, r, label).on_hover_text(label).clicked() {
                self.remove_from_queue(entry.uid);
            }
        }
    }

    /// The menu of tracks elsewhere, and what only the queue can do.
    fn queue_menu(&mut self, ui: &mut Ui, entry: &Entry, i: usize, rows: &QueueRows) {
        self.menu(ui, std::slice::from_ref(&entry.track), None);
        if Some(i) == rows.current {
            return;
        }
        ui.separator();
        if i >= rows.next() {
            let up = ui.add_enabled(i > rows.next(), egui::Button::new("Mover para cima"));
            if up.clicked() {
                self.player.move_entry(entry.uid, i - 1);
                ui.close();
            }
            let down = ui.add_enabled(i + 1 < rows.count, egui::Button::new("Mover para baixo"));
            if down.clicked() {
                self.player.move_entry(entry.uid, i + 1);
                ui.close();
            }
        }
        if ui.button("Remover da fila").clicked() {
            self.remove_from_queue(entry.uid);
            ui.close();
        }
    }

    /// While an entry is dragged: where it would go, and scrolling near the edges. It is followed
    /// here rather than by its row, which is not drawn once it scrolls out of sight.
    fn queue_drop(&mut self, ui: &mut Ui, content: Rect, entries: &[Entry], rows: &QueueRows) {
        let Some(uid) = self.queue_drag else {
            return;
        };
        let (pointer, down, cancel) = ui.input(|i| {
            let p = &i.pointer;
            (p.latest_pos(), p.primary_down(), i.key_pressed(Key::Escape))
        });
        let from = entries.iter().position(|e| e.uid == uid);
        let (Some(p), Some(from), false) = (pointer, from, cancel) else {
            self.queue_drag = None;
            return;
        };
        let to = rows.drop_at(p.y - content.top());
        if !down {
            self.queue_drag = None;
            self.player
                .move_entry(uid, if to > from { to - 1 } else { to });
            return;
        }
        // One of the listener's lands above the title of the app's ones, as it will be shown.
        let above_title = to == rows.similar && to < rows.count && !entries[from].auto;
        let y = if to == rows.count {
            rows.top(to - 1) + QUEUE_ROW
        } else {
            rows.top(to) - if above_title { QUEUE_TITLE } else { 0.0 }
        };
        let y = content.top() + y;
        let stroke = egui::Stroke::new(2.0, theme().accent);
        ui.painter().hline(content.x_range().shrink(4.0), y, stroke);
        ui.painter()
            .circle_filled(pos2(content.left() + 6.0, y), 4.0, theme().accent);
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let view = ui.clip_rect();
        let edge = 40.0;
        let speed = if p.y < view.top() + edge {
            (view.top() + edge - p.y).min(edge)
        } else if p.y > view.bottom() - edge {
            -(p.y - view.bottom() + edge).min(edge)
        } else {
            0.0
        };
        if speed != 0.0 {
            let delta = vec2(0.0, speed * 0.4);
            ui.scroll_with_delta_animation(delta, egui::style::ScrollAnimation::none());
        }
        ui.ctx().request_repaint();
    }
    fn dialogs(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut keep = true;
        let wide = matches!(dialog, Dialog::Shortcuts);
        let modal = egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(if wide { 420.0 } else { 340.0 });
            match &mut dialog {
                Dialog::NewPlaylist { name, tracks } => {
                    ui.label(RichText::new("Nova playlist").font(serif(22.0)));
                    ui.add_space(6.0);
                    let enter = name_field(ui, name);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let ready = !name.trim().is_empty();
                        let create = ui
                            .add_enabled_ui(ready, |ui| primary_button(ui, "", "Criar playlist"))
                            .inner
                            .clicked();
                        if ready && (create || enter) {
                            self.settings.playlists.push(Playlist {
                                name: name.trim().to_string(),
                                tracks: std::mem::take(tracks),
                                ..Default::default()
                            });
                            let view = View::Playlist(self.settings.playlists.len() - 1);
                            self.actions.push(Action::Go(view));
                            self.changed();
                            keep = false;
                        }
                        if secondary_button(ui, "", "Cancelar").clicked() {
                            keep = false;
                        }
                    });
                }
                Dialog::RenamePlaylist { name, at } => {
                    ui.label(RichText::new("Renomear playlist").font(serif(22.0)));
                    ui.add_space(6.0);
                    let enter = name_field(ui, name);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let ready = !name.trim().is_empty();
                        let save = ui
                            .add_enabled_ui(ready, |ui| primary_button(ui, "", "Salvar"))
                            .inner
                            .clicked();
                        if ready && (save || enter) {
                            if let Some(p) = self.settings.playlists.get_mut(*at) {
                                p.name = name.trim().to_string();
                                self.changed();
                            }
                            keep = false;
                        }
                        if secondary_button(ui, "", "Cancelar").clicked() {
                            keep = false;
                        }
                    });
                }
                Dialog::Shortcuts => {
                    ui.label(RichText::new("Atalhos").font(serif(22.0)));
                    ui.add_space(6.0);
                    egui::Grid::new("shortcut-list")
                        .spacing([24.0, 6.0])
                        .show(ui, |ui| {
                            for (keys, what) in SHORTCUTS {
                                ui.label(keys);
                                ui.label(RichText::new(what).color(theme().muted));
                                ui.end_row();
                            }
                        });
                    ui.add_space(10.0);
                    if secondary_button(ui, "", "Fechar").clicked() {
                        keep = false;
                    }
                }
                Dialog::DeletePlaylist(i) => {
                    let i = *i;
                    let name = self.settings.playlists.get(i).map(|p| p.name.clone());
                    ui.label(RichText::new("Excluir playlist").font(serif(22.0)));
                    ui.add_space(6.0);
                    let name = name.unwrap_or_default();
                    ui.label(format!(
                        "“{name}” será excluída. Os arquivos de música continuam no computador."
                    ));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary_button(ui, "", "Excluir").clicked() {
                            self.delete_playlist(i);
                            keep = false;
                        }
                        if secondary_button(ui, "", "Cancelar").clicked() {
                            keep = false;
                        }
                    });
                }
                Dialog::Notice(text) => {
                    ui.label(RichText::new("Seus dados").font(serif(22.0)));
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(text.as_str()).wrap());
                    ui.add_space(10.0);
                    if primary_button(ui, "", "Entendi").clicked() {
                        keep = false;
                    }
                }
            }
        });
        if keep && !modal.should_close() {
            self.dialog = Some(dialog);
        }
    }

    fn toast(&mut self, ctx: &Context) {
        if (self.toast.as_ref()).is_some_and(|t| t.1.elapsed() > Duration::from_secs(5)) {
            self.toast = None;
        }
        if self.toast.is_none() && self.undo.is_none() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        let mut undo = false;
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -104.0))
            .order(egui::Order::Foreground)
            .interactable(self.undo.is_some())
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                if let Some((text, _)) = &self.toast {
                    toast_card(ui, text, false);
                }
                if let Some((text, _, _)) = &self.undo {
                    undo = toast_card(ui, text, true);
                }
            });
        if undo {
            self.undo();
        }
    }
}

/// The space between the controls of the player bar's output side.
const GAP: f32 = 4.0;
/// An icon button of the player bar and the gap beside it.
const STEP: f32 = 15.0 + 18.0 + GAP;
/// The widest quality badge, the room for "FLAC 24 bits / 192 kHz", and the margin beside it.
const BADGE: f32 = 158.0 + 6.0;

/// How the output side of the player bar fills its width.
#[derive(Debug, PartialEq)]
struct Fit {
    slider: f32,
    /// How many of the sleep timer, the equalizer and the mini player, in that order, have a
    /// button of their own. The others are in a menu.
    shown: usize,
    meter: bool,
}

/// The volume, the mute button, the queue and the quality come first, then the slider grows,
/// then come the sleep timer, the equalizer, the mini player and the meter.
fn fold(width: f32, meter: bool) -> Fit {
    let rest = width - 2.0 * STEP - BADGE;
    let all = 96.0 + GAP + 3.0 * STEP;
    if rest >= all {
        let meter = meter && rest >= all + 9.0 + GAP;
        return Fit {
            slider: 96.0,
            shown: 3,
            meter,
        };
    }
    // The menu takes a place of its own.
    let slider = (rest - STEP - GAP).clamp(40.0, 96.0);
    let left = rest - STEP - slider - GAP;
    let shown = (left / STEP).floor().clamp(0.0, 2.0) as usize;
    let meter = meter && left - shown as f32 * STEP >= 9.0 + GAP;
    Fit {
        slider,
        shown,
        meter,
    }
}

/// The quality where the whole of it does not fit, like on the covers: "FLAC 24/96".
fn short_quality(track: &Track) -> String {
    match track.bits.filter(|&b| b > 1) {
        Some(b) => format!("{} {b}/{}", track.codec, output::khz(track.rate)),
        None => track.quality(),
    }
}

/// One message of the toast. True when its "Desfazer" was clicked.
fn toast_card(ui: &mut Ui, text: &str, undo: bool) -> bool {
    let margin = if undo {
        egui::Margin {
            left: 16,
            right: 6,
            top: 5,
            bottom: 5,
        }
    } else {
        egui::Margin::symmetric(16, 10)
    };
    let card = egui::Frame::new()
        .fill(theme().text)
        .corner_radius(8)
        .inner_margin(margin);
    card.show(ui, |ui| {
        ui.set_max_width(520.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).color(theme().side));
            undo && undo_button(ui)
        })
        .inner
    })
    .inner
}

/// Drawn on the toast, whose colours are the page's turned around.
fn undo_button(ui: &mut Ui) -> bool {
    let ink = theme().side;
    let text = ui
        .painter()
        .layout_no_wrap("Desfazer".into(), bold(14.0), ink);
    let (rect, response) = ui.allocate_exact_size(text.size() + vec2(24.0, 14.0), Sense::click());
    let fill = if response.hovered() { 0.24 } else { 0.12 };
    ui.painter()
        .rect_filled(rect, 6.0, ink.gamma_multiply(fill));
    ui.painter()
        .galley(rect.center() - text.size() / 2.0, text, ink);
    if response.has_focus() {
        let ring = egui::Stroke::new(1.5, ink);
        ui.painter()
            .rect_stroke(rect, 6.0, ring, egui::StrokeKind::Inside);
    }
    as_button(ui, response, "Desfazer").clicked()
}

/// The name field of the playlist dialogs. True when Enter was pressed in it.
fn name_field(ui: &mut Ui, name: &mut String) -> bool {
    let edit = TextEdit::singleline(name)
        .id(egui::Id::unique("playlist-name"))
        .hint_text("Nome")
        .desired_width(f32::INFINITY);
    let response = ui.add(edit);
    if ui.memory(|m| m.focused().is_none()) && !response.lost_focus() {
        response.request_focus();
    }
    response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}
impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.tick(ctx);
        self.follow_window(frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.covers.update(&ctx);
        self.shortcuts(&ctx);
        if self.settings.basic {
            self.back.retain(|(view, _)| !view.is_advanced());
            if self.view.is_advanced() {
                self.view = View::Home;
            }
        }
        if self.mini_frame(ui, frame) {
            self.run_actions(&ctx);
            return;
        }

        let plain = |fill, x, y| {
            egui::Frame::new()
                .fill(fill)
                .inner_margin(egui::Margin::symmetric(x, y))
        };
        egui::Panel::bottom("player")
            .exact_size(88.0)
            .show_separator_line(false)
            .frame(plain(theme().side, 0, 0))
            .show(ui, |ui| self.player_bar(ui));
        egui::Panel::left("nav")
            .exact_size(224.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(plain(theme().side, 10, 0))
            .show(ui, |ui| self.sidebar(ui));
        if self.show_queue {
            egui::Panel::right("queue")
                .exact_size(300.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(plain(theme().side, 14, 10))
                .show(ui, |ui| self.queue_panel(ui));
        }
        egui::Panel::top("search-bar")
            .exact_size(60.0)
            .show_separator_line(false)
            .frame(plain(theme().bg, 20, 0))
            .show(ui, |ui| self.top_bar(ui));
        egui::CentralPanel::no_frame()
            .frame(plain(theme().bg, 28, 0))
            .show(ui, |ui| self.page(ui));

        self.dialogs(&ctx);
        self.details(&ctx);
        self.card_window(&ctx);
        self.spectrum_window(&ctx);
        self.rip_window(&ctx);
        self.converter_window(&ctx);
        crate::organize::window(self, &ctx);
        self.toast(&ctx);
        open::overlay(&ctx);
        self.run_actions(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // One last try for everything, also what failed a moment ago.
        self.failing.clear();
        if let Some(job) = &self.converter.job {
            job.end();
        }
        self.player.finish_listen();
        self.save_listens();
        self.sounds.update();
        self.save_sounds();
        self.levels.update();
        self.save_levels();
        self.dynamics.update();
        self.save_dynamics();
        self.origins.update(&self.lib);
        self.save_origins();
        self.verifier.cancel();
        self.save_verified();
        self.save_queue();
        crate::discord::finish(&mut self.discord);
        // Nothing changed, nothing to write.
        if self.dirty.is_some() {
            self.save();
        }
        if self.library_unsaved {
            self.save_library();
        }
    }
}

/// The limits as positions of the volume. A damaged file never silences an output.
fn limits_of(settings: &Settings) -> HashMap<String, f32> {
    let part = |percent: &u8| f32::from((*percent).clamp(1, 100)) / 100.0;
    let limits = settings.limits.iter();
    limits.map(|(id, p)| (id.clone(), part(p))).collect()
}

/// A moved track keeps the day it first came, so it is not shown as new.
fn keep_dates(tracks: &mut [Track], old: &[Arc<Track>], moved: &HashMap<TrackId, TrackId>) {
    let by_id: HashMap<&TrackId, &Arc<Track>> = old.iter().map(|t| (&t.id, t)).collect();
    let first: HashMap<&TrackId, u64> = (moved.iter())
        .filter_map(|(old, new)| Some((new, by_id.get(old)?.added)))
        .collect();
    for t in tracks {
        if let Some(&added) = first.get(&t.id) {
            t.added = t.added.min(added);
        }
    }
}

/// What a scan the listener asked for found.
fn scan_result(new: usize, removed: usize) -> String {
    let mut text = match new {
        0 => "Nenhuma música nova".to_string(),
        n => count(n, "música nova", "músicas novas"),
    };
    if removed > 0 {
        text += &format!(", {}", count(removed, "removida", "removidas"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{noise, temp, write_wav};
    use egui_kittest::Harness;
    use std::path::Path;

    #[test]
    fn the_output_side_folds_its_buttons_into_a_menu_as_the_window_narrows() {
        // The output side at 1240, 1150, 1000 and 820 points.
        let all = Fit {
            slider: 96.0,
            shown: 3,
            meter: true,
        };
        assert_eq!(fold(467.0, true), all);
        assert_eq!(fold(429.0, true).shown, 1);
        let wide = fold(365.0, true);
        assert_eq!((wide.shown, wide.meter), (0, false));
        assert!(wide.slider > 80.0);
        let narrow = fold(274.0, true);
        assert_eq!((narrow.slider, narrow.shown), (40.0, 0));
        // What is left for the quality.
        assert!(274.0 - narrow.slider - 3.0 * STEP - GAP - 6.0 >= 110.0);
    }

    #[test]
    fn a_quality_too_long_for_the_bar_is_said_like_on_the_covers() {
        let track = Track {
            codec: "FLAC".into(),
            bits: Some(24),
            rate: 88_200,
            ..Default::default()
        };
        assert_eq!(short_quality(&track), "FLAC 24/88,2");
    }

    fn wav(path: &Path, frames: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_wav(path, &noise(2 * frames, 16), 44_100, 2, 16);
    }

    /// A data folder and a music folder with `a.wav` and `b.wav`.
    fn folders(name: &str) -> (PathBuf, PathBuf) {
        let (data, music) = (
            temp(&format!("{name}-data")),
            temp(&format!("{name}-music")),
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&music);
        wav(&music.join("a.wav"), 3000);
        wav(&music.join("b.wav"), 4000);
        let settings = Settings {
            folders: vec![music.clone()],
            ..Default::default()
        };
        Store::at(data.clone()).save_settings(&settings).unwrap();
        (data, music)
    }

    /// Without a window: nothing is drawn, and nothing plays.
    fn launch(data: &Path) -> Harness<'static, App> {
        let store = Store::at(data.to_path_buf());
        let mut h = Harness::builder().build_eframe(|cc| App::new(cc, store));
        scanned(&mut h);
        h
    }

    fn scanned(h: &mut Harness<'static, App>) {
        let start = Instant::now();
        while h.state().scanning() {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "the scan did not end"
            );
            std::thread::sleep(Duration::from_millis(10));
            h.step();
        }
    }

    fn rescan(h: &mut Harness<'static, App>) -> String {
        h.state_mut().toast = None;
        h.state_mut().actions.push(Action::Rescan);
        h.state_mut().run_actions(&Context::default());
        scanned(h);
        h.state()
            .toast
            .as_ref()
            .map(|t| t.0.clone())
            .unwrap_or_default()
    }

    fn id(path: &Path) -> TrackId {
        TrackId::local(path)
    }

    /// A phone that only has its lists: it asks as `android/src/lists.rs` does.
    #[derive(Default)]
    struct Phone {
        ask: sync::Ask,
        base: Option<sync::State>,
        state: sync::State,
    }

    impl Phone {
        fn meet(&mut self, app: &mut App) -> sync::Answer {
            let change = (self.base.as_ref() != Some(&self.state)).then(|| sync::Change {
                base: self.base.clone().unwrap_or_default(),
                mine: self.state.clone(),
            });
            let ask = sync::Ask {
                change,
                ..self.ask.clone()
            };
            let token = |id: &TrackId| format!("{:x}", md5::compute(id.as_str()));
            let answer = app.sync_with_phone(ask, &token);
            if self.ask.book != 0 && self.ask.book != answer.book {
                self.ask.book = 0;
                self.base = None;
                return self.meet(app);
            }
            self.ask.book = answer.book;
            self.ask.seal = answer.seal;
            self.ask.since = answer.next;
            self.ask.listens.clear();
            if let Some(state) = &answer.state {
                self.state = state.clone();
            }
            self.base = Some(self.state.clone());
            answer
        }
    }

    fn song(title: &str) -> sync::Song {
        sync::Song {
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_phone_and_the_pc_keep_the_same_lists_and_listens() {
        let (data, music) = folders("sync");
        let mut h = launch(&data);
        let (a, b) = (id(&music.join("a.wav")), id(&music.join("b.wav")));
        let app = h.state_mut();
        let list = |name: &str, tracks: &[&TrackId]| Playlist {
            name: name.into(),
            tracks: tracks.iter().map(|t| (*t).clone()).collect(),
            ..Default::default()
        };
        app.settings.playlists = vec![list("Viagem", &[&a, &b])];
        app.listens = vec![Listen {
            at: 10,
            heard: 40.0,
            id: a.clone(),
            title: "a".into(),
            ..Default::default()
        }];
        let mut phone = Phone::default();
        phone.ask.phone = "um".into();
        phone.ask.listens = vec![Listen {
            at: 20,
            heard: 50.0,
            id: TrackId::new("/storage/emulated/0/Music/lua.mp3"),
            title: "Lua".into(),
            ..Default::default()
        }];
        // Only the phone has this song, which is also its favourite.
        phone.state.favorites = vec![song("Lua")];

        // The first time nothing is lost on either side.
        let answer = phone.meet(app);
        assert_eq!(phone.state.playlists[0].songs[1].title, "b");
        assert_eq!(phone.state.favorites, [song("Lua")]);
        assert_eq!(app.settings.favorites.len(), 1);
        assert_eq!(answer.listens.len(), 1, "its own do not come back");
        assert!(answer.listens[0].id.path().is_none(), "no path is told");
        assert_eq!(app.listens.len(), 2);
        assert!(app.listens[1].id.path().is_none());
        assert_eq!(app.unsaved_listens.len(), 1);
        // Nothing changed: nothing is sent.
        let answer = phone.meet(app);
        assert!(answer.state.is_none() && answer.listens.is_empty());

        // Each side changes something else. The page that is open follows its playlist.
        app.settings.playlists.insert(0, list("Nova", &[&b]));
        app.settings.ratings.insert(a.clone(), 4);
        phone.state.playlists[0].songs.swap(0, 1);
        phone
            .state
            .favorites
            .push(phone.state.playlists[0].songs[0].clone());
        phone.meet(app);
        let names: Vec<&str> = app.settings.playlists.iter().map(|p| &*p.name).collect();
        assert_eq!(names, ["Nova", "Viagem"]);
        assert_eq!(app.settings.playlists[1].tracks, [b.clone(), a.clone()]);
        assert_eq!(app.settings.favorites[1], b);
        assert_eq!(phone.state.playlists[0].name, "Nova");
        assert_eq!(phone.state.ratings[0].stars, 4);

        // Deleted on the phone, it is deleted here.
        phone.state.playlists.remove(0);
        phone.state.favorites.clear();
        phone.meet(app);
        assert_eq!(app.settings.playlists.len(), 1);
        assert!(app.settings.favorites.is_empty());

        // The settings of the PC were lost: that deletes nothing on the phone.
        app.settings.playlists.clear();
        app.settings.ratings.clear();
        app.settings.book = 0;
        phone.meet(app);
        assert_eq!(app.settings.playlists[0].name, "Viagem");
        assert_eq!(app.settings.playlists[0].tracks, [b.clone(), a.clone()]);
        assert_eq!(app.settings.ratings[&a], 4);
        assert_eq!(phone.state.playlists.len(), 1);

        // The sound goes along only when the listener wants it.
        let before = app.settings.equalizer.clone();
        let mut loud = before.clone();
        loud.on = !loud.on;
        let sound = sync::Sound {
            equalizer: loud.clone(),
            ..Default::default()
        };
        phone.state.sound = Some(sound);
        phone.meet(app);
        assert!(app.settings.equalizer == before);
        let sound = sync::Sound {
            equalizer: loud.clone(),
            ..Default::default()
        };
        phone.state.sound = Some(sound);
        phone.base.as_mut().unwrap().sound = None;
        phone.ask.sound = true;
        phone.meet(app);
        assert!(app.settings.equalizer == loud);

        // Its file arrives, and the favourite that only the phone had is played from here.
        let of_b = app.lib.track(&b).unwrap();
        phone.state.favorites = vec![sync::Song {
            title: "c".into(),
            seconds: 0,
            ..sync::Song::of(of_b, String::new())
        }];
        phone.meet(app);
        assert!(app.settings.favorites[0].path().is_none());
        wav(&music.join("c.wav"), 2000);
        rescan(&mut h);
        assert_eq!(h.state().settings.favorites, [id(&music.join("c.wav"))]);
    }

    #[test]
    fn moved_files_keep_their_playlists_queue_and_dates() {
        let (data, music) = folders("moved");
        let mut h = launch(&data);
        let (a, moved) = (music.join("a.wav"), music.join("x").join("a.wav"));
        let app = h.state_mut();
        app.settings.playlists.push(Playlist {
            name: "Viagem".into(),
            tracks: vec![id(&a), id(&music.join("b.wav"))],
            ..Default::default()
        });
        app.settings.favorites.push(id(&a));
        app.player.enqueue(app.lib.tracks.clone());
        app.save();
        let added = app.lib.track(&id(&a)).unwrap().added;

        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&a, &moved).unwrap();
        assert_eq!(rescan(&mut h), "Nenhuma música nova");
        let app = h.state();
        assert_eq!(app.settings.playlists[0].tracks[0], id(&moved));
        assert_eq!(app.settings.favorites, [id(&moved)]);
        assert!(
            app.player
                .entries()
                .iter()
                .any(|e| e.track.id == id(&moved))
        );
        assert_eq!(app.lib.track(&id(&moved)).unwrap().added, added);
        // All of it is on disk already.
        let mut store = Store::at(data.clone());
        assert_eq!(store.settings().favorites, [id(&moved)]);
        assert!(store.queue().tracks.iter().any(|t| t.0 == id(&moved)));
        assert!(store.tracks().iter().any(|t| t.id == id(&moved)));

        wav(&music.join("c.wav"), 5000);
        wav(&music.join("d.wav"), 6000);
        assert_eq!(rescan(&mut h), "2 músicas novas");
        std::fs::remove_file(music.join("b.wav")).unwrap();
        wav(&music.join("e.wav"), 7000);
        assert_eq!(rescan(&mut h), "1 música nova, 1 removida");
        std::fs::write(music.join("f.wav"), b"nada").unwrap();
        let text = rescan(&mut h);
        assert!(text.starts_with("Nenhuma música nova. 1 arquivo não pôde ser lido"));
        assert_eq!(h.state().unreadable[0].0, music.join("f.wav"));

        // Removing a folder and adding where it went also finds the tracks.
        let other = temp("moved-other");
        let _ = std::fs::remove_dir_all(&other);
        unmeasured(&mut h);
        std::fs::rename(&music, &other).unwrap();
        h.state_mut().actions.push(Action::RemoveFolder(0));
        h.state_mut().run_actions(&Context::default());
        // The music stays while the removal can be undone.
        assert!(!h.state().lib.tracks.is_empty());
        h.state_mut().end_undo();
        scanned(&mut h);
        assert!(h.state().lib.tracks.is_empty());
        h.state_mut().add_folder(other.clone());
        scanned(&mut h);
        let favorites = &h.state().settings.favorites;
        assert_eq!(favorites, &[id(&other.join("x").join("a.wav"))]);
    }

    /// Waits for the measures of sound and dynamic range: a file, or the folder it is in, cannot be
    /// moved while one of them has it open.
    fn unmeasured(h: &mut Harness<'static, App>) {
        let start = Instant::now();
        while h.state().sounds.missing() + h.state().dynamics.missing() > 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "the measures");
            std::thread::sleep(Duration::from_millis(10));
            h.step();
        }
    }

    /// Moves a file into a folder beside it and scans. Returns where it went.
    fn move_into(h: &mut Harness<'static, App>, file: &Path, folder: &str) -> PathBuf {
        unmeasured(h);
        let to = file.parent().unwrap().join(folder);
        std::fs::create_dir_all(&to).unwrap();
        let to = to.join(file.file_name().unwrap());
        std::fs::rename(file, &to).unwrap();
        rescan(h);
        to
    }

    #[test]
    fn what_can_be_undone_and_the_pages_follow_moved_files() {
        let (data, music) = folders("moved-undo");
        let mut h = launch(&data);
        let a = music.join("a.wav");
        let app = h.state_mut();
        app.go(View::Album(id(&a)));
        app.go(View::Tracks);
        app.go(View::Album(id(&a)));
        app.player.enqueue(app.lib.tracks.clone());
        app.offer_undo("", Undo::Queue(app.player.entries(), None));
        let a = move_into(&mut h, &a, "x");
        let app = h.state();
        assert_eq!(app.view, View::Album(id(&a)));
        assert_eq!(app.back[1].0, View::Album(id(&a)));
        let Some((_, _, Undo::Queue(entries, _))) = &app.undo else {
            panic!("the queue cannot be undone");
        };
        let track = app.lib.track(&id(&a)).unwrap();
        assert!(entries.iter().any(|e| Arc::ptr_eq(&e.track, track)));

        h.state_mut()
            .offer_undo("", Undo::PlaylistTrack(0, 0, id(&a)));
        let a = move_into(&mut h, &a, "y");
        let undone = &h.state().undo;
        assert!(matches!(undone, Some((_, _, Undo::PlaylistTrack(0, 0, t))) if *t == id(&a)));

        let playlist = Playlist {
            tracks: vec![id(&a)],
            ..Default::default()
        };
        h.state_mut()
            .offer_undo("", Undo::Playlist(0, playlist, false));
        let a = move_into(&mut h, &a, "z");
        let undone = &h.state().undo;
        assert!(matches!(undone, Some((_, _, Undo::Playlist(_, p, _))) if p.tracks == [id(&a)]));
    }

    fn remove_folder(h: &mut Harness<'static, App>) {
        h.state_mut().actions.push(Action::RemoveFolder(0));
        h.state_mut().run_actions(&Context::default());
        assert!(h.state().undo.is_some());
    }

    #[test]
    fn a_folder_brought_back_is_read_again() {
        let (data, _) = folders("folder-undo");
        let mut h = launch(&data);
        remove_folder(&mut h);
        // Another scan meanwhile takes its music away.
        rescan(&mut h);
        assert!(h.state().lib.tracks.is_empty());
        h.state_mut().undo();
        scanned(&mut h);
        assert_eq!(h.state().lib.tracks.len(), 2);
    }

    #[test]
    fn a_folder_taken_out_leaves_also_while_nothing_is_drawn() {
        let (data, _) = folders("folder-hidden");
        let mut h = launch(&data);
        remove_folder(&mut h);
        let app = h.state_mut();
        if let Some(undo) = &mut app.undo {
            undo.1 = Instant::now() - UNDO_TIME - Duration::from_millis(1);
        }
        app.tick(&Context::default());
        assert!(app.undo.is_none());
        scanned(&mut h);
        assert!(h.state().lib.tracks.is_empty());
    }

    #[test]
    fn a_damaged_library_does_not_cost_the_queue() {
        let (data, music) = folders("held");
        let mut h = launch(&data);
        h.state().player.enqueue(h.state().lib.tracks.clone());
        eframe::App::on_exit(h.state_mut(), None);
        drop(h);
        std::fs::write(data.join("library.json"), b"[{ damaged").unwrap();

        let store = Store::at(data.clone());
        let mut h = Harness::builder().build_eframe(|cc| App::new(cc, store));
        h.state_mut().save_queue();
        assert_eq!(Store::at(data.clone()).queue().tracks.len(), 2);
        scanned(&mut h);
        let queue: Vec<TrackId> = (h.state().player.entries().iter())
            .map(|e| e.track.id.clone())
            .collect();
        assert_eq!(queue, [id(&music.join("a.wav")), id(&music.join("b.wav"))]);
        assert!(!h.state().held);
    }

    #[test]
    fn a_failed_save_is_tried_again_and_told_once() {
        let (data, _) = folders("retry");
        let mut h = launch(&data);
        let app = h.state_mut();
        // A folder where the file goes makes writing fail.
        let blocked = [data.join("settings.json.new"), data.join("listens.jsonl")];
        for path in &blocked {
            std::fs::create_dir_all(path).unwrap();
        }
        app.settings.theme = "neon".into();
        app.changed();
        let listen = Listen {
            title: "Maré".into(),
            ..Default::default()
        };
        app.listens.push(listen.clone());
        app.unsaved_listens.push(listen);
        app.save();
        app.save_listens();
        assert!(app.toast.take().is_some());
        assert!(app.dirty.is_some());
        let past = Instant::now() - RETRY;
        app.failing.values_mut().for_each(|t| *t = past);
        app.save();
        app.save_listens();
        assert!(app.toast.is_none(), "the same error came again");

        for path in &blocked {
            std::fs::remove_dir_all(path).unwrap();
        }
        app.failing.values_mut().for_each(|t| *t = past);
        app.save();
        app.save_listens();
        assert!(app.dirty.is_none() && app.failing.is_empty());
        assert_eq!(Store::at(data.clone()).settings().theme, "neon");
        assert_eq!(app.listens.len(), 1);
        assert_eq!(Store::at(data).listens().len(), 1);
    }

    #[test]
    fn a_crashed_scan_ends_with_a_message() {
        let (data, _) = folders("crashed");
        let mut h = launch(&data);
        let (tx, rx) = mpsc::channel::<ScanEvent>();
        drop(tx);
        h.state_mut().scan = Some(rx);
        h.state_mut().asked = Some((0, 0));
        h.step();
        assert!(!h.state().scanning());
        let toast = h.state().toast.as_ref().unwrap();
        assert!(toast.0.contains("parou no meio"));
    }

    #[test]
    fn a_scan_result_reads_naturally() {
        assert_eq!(scan_result(0, 0), "Nenhuma música nova");
        assert_eq!(scan_result(1, 0), "1 música nova");
        assert_eq!(scan_result(3, 2), "3 músicas novas, 2 removidas");
    }

    #[test]
    fn the_sleep_timer_holds_back_autoplay_and_pauses_without_touching_the_volume() {
        use crate::sleep::{Choice, FIRED, Timer, choose};
        let (data, music) = folders("sleep");
        // Long enough to go on playing through the test.
        wav(&music.join("a.wav"), 44_100 * 30);
        let mut h = launch(&data);
        let app = h.state_mut();
        app.player.set_volume(0.0);
        app.settings.at_end = Some(AtEnd::Similar);
        let (volume, saved) = (app.player.local_volume(), app.settings.volume);
        while h.state().sounds.missing() > 0 {
            std::thread::sleep(Duration::from_millis(10));
            h.step();
        }
        let app = h.state_mut();
        let a = app.lib.track(&id(&music.join("a.wav"))).unwrap().clone();
        app.play(vec![a], 0);
        let uid = app.player.current().unwrap().uid;
        choose(app, Choice::Track, Instant::now());
        assert_eq!(app.player.end_after(), Some(uid));
        app.keep_playing();
        assert_eq!(app.player.entries().len(), 1, "autoplay added songs");
        choose(app, Choice::Off, Instant::now());
        assert_eq!(app.player.end_after(), None);
        app.keep_playing();
        assert!(app.player.entries().len() > 1, "autoplay is off anyway");

        choose(app, Choice::Minutes(15), Instant::now());
        assert!(matches!(app.sleep.timer(), Some(Timer::At(_))));
        let ended = app.player.ended();
        app.sleep.set(Timer::At(Instant::now()), ended);
        assert!(app.player.is_playing());
        app.tick(&Context::default());
        assert!(!app.player.is_playing());
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some(FIRED));
        assert_eq!(app.sleep.timer(), None);
        assert_eq!(app.player.local_volume(), volume);
        assert_eq!(app.settings.volume, saved);
        app.player.toggle();
        assert!(app.player.is_playing(), "play did not play");
        app.player.pause();
    }

    #[test]
    fn taskbar_buttons_play_pause_and_skip() {
        use crate::taskbar::{Button, Event};
        let (data, _) = folders("taskbar");
        let mut h = launch(&data);
        let app = h.state_mut();
        app.player.set_volume(0.0);
        let tracks = app.lib.tracks.clone();
        app.play(tracks, 0);
        let first = app.player.current().unwrap().uid;
        let press = |h: &mut Harness<'static, App>, b: Button| {
            h.state().taskbar.sender().send(Event::Pressed(b)).unwrap();
            h.step();
        };
        press(&mut h, Button::Next);
        assert_ne!(h.state().player.current().unwrap().uid, first);
        press(&mut h, Button::Previous);
        assert_eq!(h.state().player.current().unwrap().uid, first);
        let playing = h.state().player.is_playing();
        press(&mut h, Button::Toggle);
        assert_ne!(h.state().player.is_playing(), playing);
    }
}
