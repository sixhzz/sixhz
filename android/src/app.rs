//! The phone's app: its state, what it does on each frame, and the frame of the screens: the
//! page, the bar of what plays and the tabs, inside the bars of the system.
//!
//! While no screen is drawn, as with the screen off, the keeper thread of [`crate::bridge`] goes on
//! saving the queue and telling the lock screen what plays.

use crate::bridge::{self, Kept, Permission};
use crate::client::{self, Pc, PcFiles};
use crate::covers::Covers;
use crate::downloads::{self, Downloads};
use crate::downloads_page::Copies;
use crate::edit::Edit;
use crate::eq::Equalizer;
use crate::folders::Folders;
use crate::library::{self, Library, ScanEvent, Track};
use crate::link::{self, Here, Listing};
use crate::lists::{Listed, Lists};
use crate::loudness::{Leveling, Levels};
use crate::lyrics::LyricsPage;
use crate::onward::AtEnd;
use crate::output::{Aim, DeviceInfo};
use crate::outs::{self, Chosen, Out, Rate};
use crate::pc::Remote;
use crate::player::Player;
use crate::recap::RecapPage;
use crate::servers::Servers;
use crate::sleep::Sleep;
use crate::som::Som;
use crate::source::{LocalFiles, Sources, TrackId};
use crate::store::{Settings, Store};
use crate::streaming::{Desk, Online, Service};
use crate::touch::Start;
use crate::tuning::Number;
use crate::twins_page::Twins;
use crate::usb;
use crate::widgets::*;
use eframe::egui::{self, Context, Key};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Home,
    Search,
    Pc,
    Settings,
}

/// Which library a page shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shelf {
    Phone,
    Pc,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Section {
    Albums,
    Artists,
    Tracks,
    Playlists,
    Folders,
}

/// A page opened over the first page of a tab.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Album(Shelf, usize),
    Artist(Shelf, usize),
    /// One of [`Folders`].
    Folder(Shelf, usize),
    List(Listed),
    /// The playlists that make themselves.
    Smart,
    /// The same song in more than one file.
    Twins,
    Recap,
    Notices,
    /// The accounts of Qobuz and Tidal. Only in the advanced mode.
    Streaming,
}

impl Page {
    /// Shows something of a library, by its place there.
    fn is_of(self, shelf: Shelf) -> bool {
        matches!(self, Page::Album(s, _) | Page::Artist(s, _) | Page::Folder(s, _) if s == shelf)
    }
}

/// What covers the screen from below.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sheet {
    Player,
    Queue,
    Path,
    Sleep,
    /// The equalizer and all that goes with it.
    Sound,
    /// The keypad, for a number of the equalizer.
    Number(Number),
    /// The name of a preset.
    Name,
    /// Where the sound goes, and at what rate.
    Output,
    /// The most the volume may be on the output in [`Som::limited`].
    Limit,
    /// The player of the PC, and its queue.
    Pc,
    PcQueue,
    /// The playlist for the songs that were chosen.
    AddTo,
    /// The name of a new playlist, or another name for one.
    ListName(Option<usize>),
    DeleteList(usize),
    /// The stars of what plays.
    Rating,
    Lyrics,
    /// The tags of a track or of an album.
    Edit,
    /// Copies in another format.
    Convert,
    LastFm,
    Servers,
    /// The shared queue.
    Party,
    Spectrum,
    /// The comparison of an album with the rips of others.
    Rip,
}

/// Which field the keypad of the PC page types into.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Field {
    #[default]
    Address,
    Code,
}

/// Finding the PC, pairing with it and reading its library.
#[derive(Default)]
pub struct PcLink {
    pub address: String,
    pub code: String,
    pub field: Field,
    pub found: Vec<(SocketAddr, Here)>,
    pub finding: Option<Receiver<Vec<(SocketAddr, Here)>>>,
    pub pairing: Option<Receiver<anyhow::Result<Pc>>>,
    pub loading: Option<Receiver<anyhow::Result<Listing>>>,
    pub error: Option<String>,
    /// Its library was asked for since the app opened.
    pub asked: bool,
}

/// Where the sound can go and where it goes.
#[derive(Default)]
pub struct Outputs {
    pub outs: Vec<Out>,
    pub dacs: Vec<DeviceInfo>,
    /// The rate of the mixer of Android, when it says.
    pub mixer: Option<u32>,
    /// The changes already looked at.
    seen: Option<(u64, u64)>,
    /// What the player was last told.
    device: Option<String>,
    rate: Aim,
}

pub struct App {
    pub player: Arc<Player>,
    pub sleep: Sleep,
    /// The output whose equalizer is shown. See [`Player::heard_on`].
    heard_at: String,
    pub settings: Settings,
    store: Store,
    pub lib: Arc<Library>,
    /// The devices of the network that can play, and what gives them the music.
    pub speakers: crate::cast::Finder,
    cast_media: Option<Arc<crate::cast_media::MediaServer>>,
    pub servers: Servers,
    /// The version of the servers that is in the library.
    served: u64,
    pub server_form: crate::servers_page::Form,
    /// The pages of Qobuz and Tidal, and the one that is open.
    pub desks: [Desk; 2],
    pub service: Service,
    pub pc_lib: Arc<Library>,
    /// Says what plays after the queue.
    guide: crate::onward::Guide,
    /// The impulse of the room correction, once it was needed.
    impulse: Option<Arc<crate::room::Impulse>>,
    pc_files: PcFiles,
    pub downloads: Arc<Downloads>,
    pub copies: Copies,
    /// What the car was last told of.
    pub car: crate::car::Told,
    covers: Covers,
    sources: Sources,
    pub social: crate::social::Social,
    /// The spectrogram, while its sheet is open.
    pub spectrum: Option<crate::spectrum::Look>,
    pub rip: Option<crate::rip::Check>,
    levels: Levels,
    levels_sent: u64,
    scan: Option<Receiver<ScanEvent>>,
    /// Files changed while the folders were being read.
    scan_again: bool,
    pub scanned: usize,
    library_unsaved: bool,
    pub tab: Tab,
    /// Opened over the first page of the tab, the newest last.
    pub pages: Vec<Page>,
    /// What covers the page, the newest last.
    pub sheets: Vec<Sheet>,
    /// The sheet in front is drawn for the first time.
    pub fresh: bool,
    /// The height that the sheet in front has, in points.
    pub room: f32,
    front: Option<Sheet>,
    pub out: Outputs,
    pub som: Som,
    pub remote: Remote,
    pub sections: [Section; 2],
    /// Of each library, made when they are first shown.
    folders: [Arc<Folders>; 2],
    pub lists: Lists,
    pub edit: Edit,
    pub converter: crate::convert_page::Converter,
    pub twins: Twins,
    pub words: LyricsPage,
    pub about: crate::about::Lookup,
    pub recap: RecapPage,
    pub search: String,
    pub link: PcLink,
    /// Where the seek bar is being dragged to.
    pub seeking: Option<f64>,
    toast: Option<(String, Instant)>,
    dirty: Option<Instant>,
    answers: u64,
    /// What the bars of the system cover, in points, and when that was asked.
    insets: ([f32; 4], Option<Instant>),
    /// The saved queue waits for the library, which is read again on the first start.
    held: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What the screens are made for at least, in points.
const NARROWEST: f32 = 300.0;

/// One of `n`, for the first track when they are shuffled.
pub fn any_of(n: usize) -> usize {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as usize);
    nanos / 100 % n.max(1)
}

/// Bigger text and controls than on the PC, for a finger and a small screen.
pub fn look(ctx: &Context) {
    install_theme(ctx);
    bridge::bars(theme().light);
    ctx.all_styles_mut(|style| {
        for (text, font) in [
            (egui::TextStyle::Body, body(16.0)),
            (egui::TextStyle::Button, body(16.0)),
            (egui::TextStyle::Small, body(13.0)),
            (egui::TextStyle::Heading, serif(28.0)),
        ] {
            style.text_styles.insert(text, font);
        }
        style.spacing.interact_size.y = 44.0;
        style.spacing.button_padding = egui::vec2(16.0, 12.0);
        style.spacing.slider_width = 220.0;
        style.spacing.scroll.bar_width = 6.0;
    });
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, dir: PathBuf) -> App {
        install_fonts(&cc.egui_ctx);
        let app = App::start(&cc.egui_ctx, dir);
        look(&cc.egui_ctx);
        app
    }

    /// Everything but the looks: see also `behind.rs`.
    pub fn start(ctx: &Context, dir: PathBuf) -> App {
        let mut store = Store::open(dir);
        let settings = store.settings();
        crate::theme::choose(&settings.theme);
        // The music may have gone on without screens: then these take up the player it plays on.
        let kept = bridge::kept(ctx);
        let fresh = kept.is_none();
        let Kept {
            player,
            sources,
            pc_files,
            servers,
            downloads,
            sleep,
        } = kept.unwrap_or_else(|| {
            usb::start(store.dir());
            let pc_files = PcFiles::default();
            let servers = Servers::open(store.dir(), bridge::repaint);
            let sources = Sources::new(vec![
                Box::new(LocalFiles),
                Box::new(pc_files.clone()),
                Box::new(servers.clone()),
                Box::new(Online),
            ]);
            *pc_files.0.write().unwrap_or_else(|e| e.into_inner()) = settings.pc.clone();
            let own = bridge::own_folder().unwrap_or_else(|| store.dir().join("music"));
            Kept {
                downloads: Downloads::open(&own, store.dir(), pc_files.clone()),
                player: Arc::new(Player::new(sources.clone())),
                sources,
                pc_files,
                servers,
                sleep: Sleep::default(),
            }
        });
        *pc_files.0.write().unwrap_or_else(|e| e.into_inner()) = settings.pc.clone();
        crate::limits::set(&settings.limits);
        if fresh {
            if !settings.basic {
                player.set_equalizer(settings.equalizer.clone());
                player.set_shaping(settings.shaping.clone());
                player.set_effect(settings.effect);
            }
            player.readout().turn_off(settings.basic);
        }
        let data = store.dir().to_path_buf();
        let (work, measures) = crate::analysis::start(ctx, sources.clone(), data.clone());
        let mut tracks = store.tracks();
        let served = servers.version();
        tracks.extend(servers.tracks());
        let lib = Arc::new(Library::new(tracks));
        let pc_lib = Arc::new(Library::new(store.pc_tracks()));
        let saved = store.queue();
        if fresh {
            player.restore(&saved, |id| {
                lib.track(id).or_else(|| pc_lib.track(id)).cloned()
            });
        }
        let held = player.entries().is_empty() && !saved.tracks.is_empty();
        let files = (
            sources.clone(),
            pc_files.clone(),
            servers.clone(),
            downloads.clone(),
        );
        bridge::keep(player.clone(), files, data, saved, ctx);
        let out = Outputs {
            // Telling the player again would make it start over.
            device: player.output().0,
            rate: player.out_rate(),
            ..Default::default()
        };
        let lists = Lists::open(store.dir(), ctx);
        let mut app = App {
            lists,
            edit: Edit::open(store.dir()),
            converter: Default::default(),
            twins: Twins::default(),
            words: LyricsPage::default(),
            about: Default::default(),
            speakers: Default::default(),
            cast_media: None,
            recap: RecapPage::default(),
            folders: Default::default(),
            player,
            sleep,
            store,
            lib,
            pc_lib,
            servers,
            served,
            server_form: Default::default(),
            desks: Service::ALL.map(Desk::new),
            service: Service::default(),
            guide: Default::default(),
            impulse: None,
            pc_files,
            downloads,
            copies: Copies::default(),
            car: Default::default(),
            covers: Covers::new(ctx, sources.clone()),
            sources,
            social: Default::default(),
            spectrum: None,
            rip: None,
            levels: Levels::new((work, measures.loudness)),
            levels_sent: 0,
            scan: None,
            scan_again: false,
            scanned: 0,
            library_unsaved: false,
            tab: Tab::Home,
            pages: Vec::new(),
            sheets: Vec::new(),
            fresh: false,
            room: 0.0,
            front: None,
            out,
            som: Som::default(),
            remote: Remote::default(),
            sections: [Section::Albums; 2],
            search: String::new(),
            link: PcLink::default(),
            seeking: None,
            toast: None,
            dirty: None,
            answers: bridge::answers(),
            heard_at: String::new(),
            insets: ([0.0; 4], None),
            held,
            settings,
        };
        app.apply_crossfade();
        app.share_equalizers();
        app.apply_dsd();
        app.apply_room();
        app.follow_levels();
        app.follow_outputs();
        app.follow_pc(ctx);
        app.start_scan();
        app.servers.freshen();
        crate::social::start(&app.data_dir(), !app.settings.basic);
        // Not before: the sound must go where the listener chose, as loud as they chose.
        bridge::begun();
        app
    }

    pub fn library(&self, shelf: Shelf) -> &Arc<Library> {
        match shelf {
            Shelf::Phone => &self.lib,
            Shelf::Pc => &self.pc_lib,
        }
    }

    pub fn folders(&mut self, shelf: Shelf) -> Arc<Folders> {
        let lib = self.library(shelf).clone();
        let folders = &mut self.folders[shelf as usize];
        if !folders.is_of(&lib) {
            *folders = Arc::new(Folders::new(lib));
        }
        folders.clone()
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Reads the music folders again, if the app may.
    pub fn start_scan(&mut self) {
        if self.scan.is_some() {
            self.scan_again = true;
            return;
        }
        let mut folders = vec![self.downloads.dir().to_path_buf()];
        if bridge::has(Permission::Music) {
            folders.extend(bridge::music_folders());
        } else if !self.lib.files().iter().all(|t| downloads::is_copy(t)) {
            // Without the permission the others would be taken for deleted.
            return;
        }
        folders.retain(|f| f.is_dir());
        self.scan_again = false;
        let (tx, rx) = mpsc::channel();
        let known = self.lib.files();
        self.scanned = 0;
        self.scan = Some(rx);
        std::thread::spawn(move || library::scan(&folders, known, now(), &tx));
    }

    /// The library with these files and what the servers have now.
    fn new_library(&mut self, mut tracks: Vec<Track>, moved: &HashMap<TrackId, TrackId>) {
        self.served = self.servers.version();
        tracks.extend(self.servers.tracks());
        self.lib = Arc::new(Library::new(tracks));
        self.follow_moved(moved);
        // What the queue says of them may have been corrected.
        let lib = self.lib.clone();
        self.player.relink(|id| lib.track(id).cloned());
        self.covers.clear();
        self.pages.retain(|p| !p.is_of(Shelf::Phone));
        self.follow_levels();
    }

    fn finish_scan(&mut self, tracks: Vec<Track>) {
        self.scan = None;
        if !self.lib.is_made_of(&tracks) {
            let moved = library::relink(&self.lib.files(), &tracks);
            self.new_library(tracks, &moved);
            self.library_unsaved = true;
        }
        if self.held && !self.lib.tracks.is_empty() {
            self.held = false;
            let saved = self.store.queue();
            let (lib, pc) = (self.lib.clone(), self.pc_lib.clone());
            if self.player.entries().is_empty() {
                self.player
                    .restore(&saved, |id| lib.track(id).or_else(|| pc.track(id)).cloned());
            }
        }
        if self.library_unsaved {
            let result = self.store.save_tracks(&self.lib.files());
            self.library_unsaved = result.is_err();
            if let Err(e) = result {
                self.notify(format!("Não foi possível salvar a biblioteca: {e}"));
            }
        }
        if self.scan_again {
            self.start_scan();
        }
    }

    /// Where the music and its covers come from, for other threads.
    pub fn sources(&self) -> Sources {
        self.sources.clone()
    }

    pub fn data_dir(&self) -> PathBuf {
        self.store.dir().to_path_buf()
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    pub fn changed(&mut self) {
        self.dirty.get_or_insert_with(Instant::now);
    }

    fn save(&mut self) {
        self.dirty = None;
        if let Err(e) = self.store.save_settings(&self.settings) {
            crate::log::write(&format!("could not save the settings: {e}"));
            self.notify(format!("Não foi possível salvar seus ajustes: {e}"));
        }
    }

    /// Gives the player the equalizer of each output, when they have their own.
    fn share_equalizers(&self) {
        let own = self.settings.own_equalizers && !self.settings.basic;
        let all = || self.settings.equalizers.clone().into_iter().collect();
        self.player.set_own_equalizers(own.then(all));
    }

    /// Shows the equalizer of the output that plays now, which the player changed by itself. One
    /// that is new starts with that of now.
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

    pub fn set_effect(&mut self, effect: crate::effect::Effect) {
        self.settings.effect = effect;
        self.apply_effect();
        self.changed();
    }

    fn apply_effect(&self) {
        self.player.set_effect(match self.settings.basic {
            true => Default::default(),
            false => self.settings.effect,
        });
    }

    pub fn set_equalizer(&mut self, equalizer: Equalizer) {
        self.settings.equalizer = equalizer;
        self.keep_own_equalizer();
        self.player.set_equalizer(self.equalizer());
        self.changed();
        if self.settings.sync_sound {
            self.lists.soon();
        }
    }

    pub fn set_leveling(&mut self, leveling: Leveling) {
        self.settings.leveling = leveling;
        self.levels_sent = u64::MAX;
        self.follow_levels();
        self.changed();
    }

    pub fn set_theme(&mut self, ctx: &Context, id: &str) {
        crate::theme::choose(id);
        self.settings.theme = id.to_string();
        look(ctx);
        self.changed();
    }

    /// The equalizer that acts: none in the basic mode.
    pub fn equalizer(&self) -> Equalizer {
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

    /// Where the sound should go. The basic mode always plays through Android.
    pub fn chosen_output(&self) -> Chosen {
        let chosen = &self.settings.output;
        match self.settings.basic && chosen.direct().is_some() {
            true => Chosen::default(),
            false => chosen.clone(),
        }
    }

    /// Every setting stays as it is: the basic mode only does not use those of the advanced one.
    pub fn set_basic(&mut self, ctx: &Context, basic: bool) {
        if basic == self.settings.basic {
            return;
        }
        // Android has a volume of its own, which may be much louder than that of the DAC.
        if basic && usb::steers() && self.player.is_playing() {
            self.player.pause();
            self.notify("O som saiu do DAC direto. Confira o volume do celular antes de tocar.");
        }
        self.settings.basic = basic;
        if basic {
            // Back here, and silent: the phone may be louder than the device was.
            if self.player.casting().is_some() {
                self.player.pause();
                self.player.stop_cast();
            }
            self.speakers = Default::default();
            let only = |p: &Page| matches!(p, Page::Twins | Page::Recap | Page::Streaming);
            self.pages.retain(|p| !only(p));
            self.words = LyricsPage::default();
            self.recap = RecapPage::default();
            self.twins = Twins::default();
        }
        self.changed();
        self.share_in_mode(basic);
        self.player.readout().turn_off(basic);
        self.player.set_equalizer(self.equalizer());
        self.apply_crossfade();
        self.apply_shaping();
        self.apply_effect();
        self.share_equalizers();
        self.apply_dsd();
        self.apply_room();
        if basic {
            // What was measured is let go of, and the thread that measures ends.
            if let Some(saved) = self.levels.save() {
                let _ = self.store.save_loudness(&saved);
            }
            let sources = Sources::new(vec![Box::new(LocalFiles)]);
            let dir = self.store.dir().to_path_buf();
            let (work, measures) = crate::analysis::start(ctx, sources, dir);
            self.levels = Levels::new((work, measures.loudness));
        }
        self.follow_levels();
        self.levels_sent = u64::MAX;
        self.apply_output();
        if !basic {
            usb::ask_for_chosen();
        }
    }

    /// The most the volume of `output` may be, in percent, 100 for no limit. What plays now goes
    /// on as loud as it is, or softer, also when a limit is taken away.
    pub fn set_limit(&mut self, output: &Chosen, percent: u8) {
        let heard = usb::volume();
        if percent >= 100 {
            self.settings.limits.remove(&output.key());
        } else {
            self.settings.limits.insert(output.key(), percent);
        }
        crate::limits::set(&self.settings.limits);
        if usb::steers() {
            usb::set_volume(heard);
            // The number is on the screen already.
            let _ = usb::take_note();
        }
        bridge::hold_volume();
        self.changed();
    }

    /// Measures loudness only for someone who wants it evened out.
    fn follow_levels(&mut self) {
        if self.leveling() != Leveling::Off {
            self.levels.follow(&self.lib);
        }
    }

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

    pub fn set_at_end(&mut self, ending: AtEnd) {
        self.settings.at_end = ending;
        self.changed();
    }

    pub fn set_crossfade(&mut self, seconds: u8) {
        self.settings.crossfade = seconds;
        self.apply_crossfade();
        self.changed();
    }

    /// Only of the advanced mode.
    fn apply_crossfade(&self) {
        let basic = self.settings.basic;
        self.player
            .set_crossfade(if basic { 0 } else { self.settings.crossfade });
    }

    /// Tells the player which impulse corrects the sound, reading it when it is first needed.
    fn apply_room(&mut self) {
        let on = self.settings.room.on && !self.settings.basic;
        if on && self.impulse.is_none() {
            self.impulse = self.settings.room.load(self.store.dir());
        }
        self.player.set_room(self.impulse.clone().filter(|_| on));
    }

    pub fn impulse(&self) -> Option<&crate::room::Impulse> {
        self.impulse.as_deref()
    }

    pub fn set_room_on(&mut self, on: bool) {
        self.settings.room.on = on;
        self.apply_room();
        self.changed();
    }

    /// The file the listener chose for the correction of the room.
    fn take_room(&mut self, name: &str, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return self.notify("Não foi possível ler o arquivo.");
        }
        match crate::room::Choice::take(self.store.dir(), name, bytes) {
            Ok((choice, impulse)) => {
                self.settings.room = choice;
                self.impulse = Some(impulse);
                self.apply_room();
                self.changed();
            }
            Err(text) => self.notify(text),
        }
    }

    pub fn remove_room(&mut self) {
        self.settings.room.remove(self.store.dir());
        self.impulse = None;
        self.apply_room();
        self.changed();
    }

    /// Tells the player what comes after the queue, unless the sleep timer ends with it. It goes
    /// on knowing while there are no screens.
    fn follow_ending(&mut self) {
        let goes_on = self.settings.at_end != AtEnd::Stop && !self.sleep.ends_the_queue();
        let libs = if goes_on {
            vec![&self.lib, &self.pc_lib]
        } else {
            vec![]
        };
        self.guide.follow(&self.player, &libs);
    }

    /// Plays `tracks` from `start` on, here or on the PC, wherever the music goes now.
    pub fn play(&mut self, tracks: Vec<Arc<Track>>, start: usize) {
        if self.remote.on {
            return self.play_on_pc(tracks, start, None);
        }
        self.player.play(tracks, start);
    }

    /// The buttons "Tocar tudo" and "Aleatório".
    pub fn play_all(&mut self, tracks: Vec<Arc<Track>>, how: Start) {
        let shuffled = how == Start::Shuffled;
        // Shuffled, the first one is any of them too.
        let start = if shuffled { any_of(tracks.len()) } else { 0 };
        if self.remote.on {
            return self.play_on_pc(tracks, start, Some(shuffled));
        }
        self.player.set_shuffle(shuffled);
        self.player.play(tracks, start);
    }

    /// Puts tracks in the queue that plays now, after the current one or at its end.
    pub fn add(&mut self, tracks: Vec<Arc<Track>>, next: bool) {
        if self.remote.on {
            return self.add_on_pc(&tracks, next);
        }
        if next {
            self.player.play_next(tracks);
        } else {
            self.player.enqueue(tracks);
        }
    }

    pub fn open_spectrum(&mut self, ctx: &Context, track: &Arc<Track>) {
        let look = crate::spectrum::Look::open(ctx, self.sources(), track.clone());
        self.spectrum = Some(look);
        self.open(Sheet::Spectrum);
    }

    pub fn open(&mut self, sheet: Sheet) {
        self.sheets.push(sheet);
    }

    /// Closes the sheet in front.
    pub fn close(&mut self) {
        if let Some(
            Sheet::Name | Sheet::ListName(_) | Sheet::Edit | Sheet::LastFm | Sheet::Servers,
        ) = self.sheets.pop()
        {
            bridge::keyboard(false);
        }
    }

    /// Looks again at what is plugged in, when Android says that something changed, and keeps the
    /// player on what the listener chose.
    fn follow_outputs(&mut self) {
        let now = (bridge::output_changes(), usb::changes());
        if self.out.seen == Some(now) {
            return;
        }
        self.out.seen = Some(now);
        let was_here = self.output_id().is_some();
        let name = self.chosen_output().label(&self.out.dacs);
        self.out.outs = bridge::outputs();
        self.out.dacs = usb::list();
        self.out.mixer = bridge::mixer_rate();
        if was_here && self.output_id().is_none() {
            self.notify(format!("“{name}” foi desconectado."));
        }
        self.apply_output();
    }

    /// What was chosen, as the player knows it: None while it is not there.
    fn output_id(&self) -> Option<Option<String>> {
        let chosen = self.chosen_output();
        chosen.engine_id(&self.out.outs, &self.out.dacs)
    }

    /// Tells the player where to play and at what rate. While the chosen output is away the player
    /// keeps its old number: that is how it knows that it went, and pauses.
    fn apply_output(&mut self) {
        let direct = self.chosen_output().direct().is_some();
        let rate = match self.settings.basic {
            true => Aim::Own,
            false => self.settings.rate.aim(self.out.mixer, direct),
        };
        if rate != self.out.rate {
            self.out.rate = rate;
            self.player.set_out_rate(rate);
        }
        if let Some(id) = self.output_id()
            && id != self.out.device
        {
            self.out.device = id.clone();
            self.player.set_output(id, direct);
        }
    }

    /// The listener chose where the sound goes. For a DAC Android asks them, and until the answer
    /// the player goes on through the mixer.
    pub fn choose_output(&mut self, chosen: Chosen) {
        let away = self.player.casting().is_some();
        self.settings.output = chosen;
        self.changed();
        self.apply_output();
        // Only once each time it is plugged in: the player may have asked already.
        usb::ask_for_chosen();
        if self.remote.on {
            self.bring_back();
        }
        if away {
            self.player.stop_cast();
        }
    }

    /// The music goes on, on a device of the network, from where it is.
    pub fn cast_to(&mut self, device: crate::cast::Device, ctx: &Context) {
        if self.player.casting().is_some_and(|d| d.id == device.id) {
            return;
        }
        if self.cast_media.is_none() {
            let folder = self.data_dir().join("cast");
            match crate::cast_media::MediaServer::start(self.sources.clone(), folder) {
                Ok(server) => self.cast_media = Some(server),
                Err(e) => {
                    crate::log::write(&format!("could not serve music to speakers: {e}"));
                    return self.notify("Não foi possível preparar a música para o aparelho.");
                }
            }
        }
        let Some(media) = self.cast_media.clone() else {
            return;
        };
        let ctx = ctx.clone();
        let wake = move || {
            bridge::wake_keeper();
            ctx.request_repaint();
        };
        let cast = crate::cast::Cast::connect(device, media, 1.0, wake);
        self.player.cast_to(cast);
        if self.remote.on {
            self.bring_back();
        }
    }

    pub fn set_dsd(&mut self, way: crate::dsd::Way, level: bool) {
        (self.settings.dsd, self.settings.dsd_quiet) = (way, !level);
        self.changed();
        self.apply_dsd();
    }

    /// In the basic mode DSD always becomes PCM.
    fn apply_dsd(&self) {
        let way = match self.settings.basic {
            true => crate::dsd::Way::Pcm,
            false => self.settings.dsd,
        };
        self.player.set_dsd(way, !self.settings.dsd_quiet);
    }

    pub fn set_rate(&mut self, rate: Rate) {
        self.settings.rate = rate;
        self.changed();
        self.apply_output();
    }

    /// The name of where the music goes now.
    pub fn output_name(&self) -> String {
        if self.remote.on {
            return self.pc_name();
        }
        if let Some(device) = self.player.casting() {
            return device.name;
        }
        // Nothing is said of it while a DAC plays without Android.
        match outs::real(&self.out.outs, bridge::routed()) {
            Some(out) => out.label(),
            None => self.chosen_output().label(&self.out.dacs),
        }
    }

    /// The cover of `key`, or the blank one with the title while it loads.
    pub fn cover(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        radius: f32,
        key: &TrackId,
        title: &str,
    ) {
        match self.covers.get(key) {
            Some(texture) => {
                egui::Image::new(&texture)
                    .corner_radius(radius)
                    .paint_at(ui, rect);
            }
            None => blank_cover(ui.painter(), rect, radius, title),
        }
    }

    /// Looks for PCs on the network, by broadcast.
    pub fn find_pcs(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.link.finding = Some(rx);
        self.link.error = None;
        std::thread::spawn(move || {
            let everyone = SocketAddr::from((Ipv4Addr::BROADCAST, link::PORT));
            let found = client::find(everyone, Duration::from_millis(1500)).unwrap_or_default();
            let _ = tx.send(found);
        });
    }

    pub fn pair(&mut self) {
        let Some(address) = client::address(&self.link.address) else {
            self.link.error = Some("Esse endereço não parece certo".into());
            return;
        };
        let code = self.link.code.clone();
        let name = (self.link.found.iter())
            .find(|f| f.0 == address)
            .map_or_else(|| "PC".into(), |f| f.1.name.clone());
        let (tx, rx) = mpsc::channel();
        self.link.pairing = Some(rx);
        self.link.error = None;
        std::thread::spawn(move || {
            let paired = client::pair(address, &code).map(|key| Pc {
                address: address.to_string(),
                key,
                name,
            });
            let _ = tx.send(paired);
        });
    }

    /// Reads the PC's library again.
    pub fn load_pc(&mut self) {
        let Some(pc) = self.settings.pc.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.link.loading = Some(rx);
        self.link.asked = true;
        self.link.error = None;
        std::thread::spawn(move || {
            let _ = tx.send(pc.library());
        });
    }

    /// Forgets the PC and its library. Its tracks leave the queue.
    pub fn forget_pc(&mut self) {
        self.settings.pc = None;
        self.downloads.cancel();
        *self.pc_files.0.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.pc_lib = Arc::new(Library::default());
        let _ = self.store.save_pc_tracks(&[]);
        self.pages.retain(|p| !p.is_of(Shelf::Pc));
        self.remote = Remote::default();
        self.sheets.clear();
        self.drop_pc_tracks();
        self.link = PcLink::default();
        self.changed();
    }

    fn follow_link(&mut self, ctx: &Context) {
        if let Some(rx) = &self.link.finding {
            match rx.try_recv() {
                Ok(found) => {
                    if let [(address, _)] = found.as_slice() {
                        self.link.address = address.to_string();
                        self.link.field = Field::Code;
                    }
                    self.link.found = found;
                    self.link.finding = None;
                }
                Err(TryRecvError::Disconnected) => self.link.finding = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.link.pairing {
            match rx.try_recv() {
                Ok(Ok(pc)) => {
                    self.link.pairing = None;
                    *self.pc_files.0.write().unwrap_or_else(|e| e.into_inner()) = Some(pc.clone());
                    self.settings.pc = Some(pc);
                    self.downloads.go_on();
                    self.link.code.clear();
                    self.follow_pc(ctx);
                    self.changed();
                    self.load_pc();
                }
                Ok(Err(e)) => {
                    self.link.pairing = None;
                    self.link.error = Some(e.to_string());
                }
                Err(TryRecvError::Disconnected) => self.link.pairing = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.link.loading {
            match rx.try_recv() {
                Ok(Ok(listing)) => {
                    self.link.loading = None;
                    self.got_pc_library(listing);
                }
                Ok(Err(e)) => {
                    self.link.loading = None;
                    self.link.error = Some(e.to_string());
                }
                Err(TryRecvError::Disconnected) => self.link.loading = None,
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    /// Its files can no longer be read. What is left goes on if it was what played.
    fn drop_pc_tracks(&mut self) {
        let of_pc = |id: &TrackId| id.as_str().starts_with(client::PREFIX);
        let entries = self.player.entries();
        if !entries.iter().any(|e| of_pc(&e.track.id)) {
            return;
        }
        let own: HashMap<TrackId, Arc<Track>> = (entries.into_iter())
            .filter(|e| !of_pc(&e.track.id))
            .map(|e| (e.track.id.clone(), e.track))
            .collect();
        let goes_on = self.player.is_playing()
            && (self.player.current()).is_some_and(|e| !of_pc(&e.track.id));
        let saved = self.player.save();
        let find = |id: &TrackId| own.get(id).cloned();
        if !self.player.take_over(&saved, find, goes_on) {
            self.player.pause();
            self.player.clear_queue();
        }
    }

    fn got_pc_library(&mut self, listing: Listing) {
        if let Some(pc) = &mut self.settings.pc
            && pc.name != listing.name
        {
            pc.name = listing.name.clone();
            self.changed();
        }
        let tracks = client::tracks(listing);
        if self.pc_lib.is_made_of(&tracks) {
            return;
        }
        self.pc_lib = Arc::new(Library::new(tracks));
        self.covers.clear();
        self.pages.retain(|p| !p.is_of(Shelf::Pc));
        // The queue keeps the tracks it has; their files are still asked for by token.
        if let Err(e) = self.store.save_pc_tracks(&self.pc_lib.files()) {
            crate::log::write(&format!("could not keep the library of the PC: {e}"));
        }
    }

    /// Everything that happens on each frame.
    pub fn tick(&mut self, ctx: &Context) {
        if let Some(rx) = &self.scan {
            let mut done = None;
            let ended = loop {
                match rx.try_recv() {
                    Ok(ScanEvent::Progress(n)) => self.scanned = n,
                    Ok(ScanEvent::Done { tracks, .. }) => done = Some(tracks),
                    Err(TryRecvError::Empty) => break false,
                    Err(TryRecvError::Disconnected) => break true,
                }
            };
            match done {
                Some(tracks) => self.finish_scan(tracks),
                None if ended => {
                    self.scan = None;
                    self.notify(
                        "A leitura das suas músicas parou no meio. Tente de novo em Ajustes.",
                    );
                }
                None => ctx.request_repaint_after(Duration::from_millis(200)),
            }
        }
        if self.served != self.servers.version() {
            let files = self.lib.files();
            let tracks = files.iter().map(|t| Track::clone(t)).collect();
            self.new_library(tracks, &HashMap::new());
        }
        // A permission was answered: there may be music to read now.
        if bridge::answers() != self.answers {
            self.answers = bridge::answers();
            self.start_scan();
        }
        if self.tab == Tab::Pc && self.settings.pc.is_some() && !self.link.asked {
            self.load_pc();
        }
        self.follow_link(ctx);
        self.follow_outputs();
        self.follow_profile();
        self.follow_own_equalizer();
        self.tick_pc(ctx);
        self.tick_lists(ctx);
        self.tick_downloads(ctx);
        self.tick_car();
        self.tick_social();
        self.tick_edit(ctx);
        self.tick_converter(ctx);
        self.tick_twins();
        if self.link.finding.is_some() || self.link.pairing.is_some() || self.link.loading.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if let Some(error) = self.player.take_error() {
            crate::log::write(&format!("could not play {error}"));
            self.notify(error);
        }
        if let Some(text) = bridge::take_word().or_else(|| self.player.update_cast()) {
            self.notify(text);
        }
        if let Some(volume) = crate::usb::take_note() {
            self.notify(volume);
        }
        if bridge::take_stopped() {
            self.sleep.cancel();
            self.notify(crate::sleep::FIRED);
        }
        if let Some(text) = crate::sleep::tick(self, ctx) {
            self.notify(text);
        }
        self.follow_ending();
        if let Some((name, bytes)) = bridge::take_file() {
            self.take_room(&name, bytes);
        }
        bridge::stop_at(self.sleep.fade_end());
        if self.levels.update()
            && let Some(saved) = self.levels.save()
            && self.store.save_loudness(&saved).is_ok()
        {
            self.levels.saved();
        }
        self.send_levels();
        if self
            .dirty
            .is_some_and(|t| t.elapsed() > Duration::from_secs(1))
        {
            self.save();
        } else if self.dirty.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.player.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// The bars of the system, asked again now and then: they move with the keyboard.
    fn insets(&mut self, ctx: &Context) -> [f32; 4] {
        let stale = self
            .insets
            .1
            .is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        if stale {
            // Larger text in Android makes everything larger here, as far as the screen allows.
            let native = ctx.native_pixels_per_point().unwrap_or(1.0);
            let width = ctx.content_rect().width() * ctx.pixels_per_point() / native;
            let zoom = bridge::font_scale().min(width / NARROWEST).max(1.0);
            ctx.set_zoom_factor(zoom);
            let ppp = native * zoom;
            self.insets = (
                bridge::insets().map(|px| px as f32 / ppp),
                Some(Instant::now()),
            );
        }
        self.insets.0
    }

    /// The back button: the sheet, the page, the first tab, then the home screen.
    fn back_key(&mut self, ctx: &Context) {
        if !ctx.input(|i| i.key_pressed(Key::BrowserBack)) {
            return;
        }
        if !self.sheets.is_empty() {
            return self.close();
        }
        if self.pages.last() == Some(&Page::Streaming)
            && self.desks[self.service as usize].album.take().is_some()
        {
            return;
        }
        if self.pages.pop().is_some() {
            return;
        }
        if self.tab != Tab::Home {
            self.tab = Tab::Home;
        } else {
            bridge::home();
        }
    }

    pub fn go(&mut self, tab: Tab) {
        if self.tab == tab {
            self.pages.clear();
        }
        self.tab = tab;
    }

    fn toast(&mut self, ctx: &Context, bottom: f32) {
        let Some((text, at)) = &self.toast else {
            return;
        };
        if at.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let text = text.clone();
        egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Tooltip)
            // The buttons under it go on working.
            .interactable(false)
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -bottom - 12.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme().text)
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_max_width(ctx.content_rect().width() - 48.0);
                        let text = egui::RichText::new(text).color(theme().side).size(15.0);
                        ui.add(egui::Label::new(text).wrap());
                    });
            });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.covers.update(&ctx);
        self.back_key(&ctx);
        let [left, top, right, bottom] = self.insets(&ctx);
        let plain = |fill, margin: egui::Margin| egui::Frame::new().fill(fill).inner_margin(margin);
        let side = |y: f32| egui::Margin {
            left: left as i8,
            right: right as i8,
            top: 0,
            bottom: y as i8,
        };
        egui::Panel::bottom("tabs")
            .exact_size(crate::pages::TABS + bottom)
            .show_separator_line(false)
            .frame(plain(theme().side, side(bottom)))
            .show(ui, |ui| crate::pages::tabs(self, ui));
        if self.remote.on {
            egui::Panel::bottom("now-pc")
                .exact_size(crate::pages::NOW)
                .show_separator_line(false)
                .frame(plain(theme().accent, side(0.0)))
                .show(ui, |ui| crate::pc::bar(self, ui));
        } else if self.player.current().is_some() {
            egui::Panel::bottom("now")
                .exact_size(crate::pages::NOW)
                .show_separator_line(false)
                .frame(plain(theme().side, side(0.0)))
                .show(ui, |ui| crate::pages::now_bar(self, ui));
        }
        let margin = egui::Margin {
            left: (left + 16.0) as i8,
            right: (right + 16.0) as i8,
            top: (top + 8.0) as i8,
            bottom: 0,
        };
        egui::CentralPanel::no_frame()
            .frame(plain(theme().bg, margin))
            .show(ui, |ui| crate::pages::page(self, ui));
        let front = self.sheets.last().copied();
        self.fresh = front != self.front;
        self.front = front;
        if let Some(sheet) = front {
            crate::pages::sheet(self, &ctx, sheet, [left, top, right, bottom]);
        }
        self.toast(&ctx, bottom + crate::pages::TABS + crate::pages::NOW);
    }
}

/// Android closes the screens without a word to eframe.
impl Drop for App {
    fn drop(&mut self) {
        bridge::leave(self.sleep);
        self.save_lists();
        if self.dirty.is_some() {
            self.save();
        }
    }
}
