//! sixhz for Android. The player, the decoders, the equalizer, the library and the look are the
//! Windows app's own files, compiled here from `../src`; this crate adds the phone's screens, its
//! sound output (AAudio, in `aaudio.rs`, or straight to a USB DAC, in `usb.rs`), the client of the
//! PC's library and the bridge to the Java part, which keeps the music going with the screen off
//! and after the app was swiped out of the recent apps.
//!
//! The modules are public so that what the phone does not use of the shared files is not taken for
//! dead code.

#[path = "../../src/about.rs"]
pub mod about;
#[path = "../../src/airplay.rs"]
pub mod airplay;
#[path = "../../src/analysis.rs"]
pub mod analysis;
pub mod app;
pub mod behind;
#[path = "../../src/blend.rs"]
pub mod blend;
#[path = "../../src/blocks.rs"]
pub mod blocks;
pub mod bridge;
pub mod car;
#[path = "../../src/card.rs"]
pub mod card;
#[path = "../../src/cast.rs"]
pub mod cast;
#[path = "../../src/cast_media.rs"]
pub mod cast_media;
#[path = "../../src/client.rs"]
pub mod client;
pub mod codec;
#[path = "../../src/convert.rs"]
pub mod convert;
pub mod convert_page;
#[path = "../../src/covers.rs"]
pub mod covers;
#[path = "../../src/crossfeed.rs"]
pub mod crossfeed;
#[path = "../../src/cue.rs"]
pub mod cue;
#[path = "../../src/decode.rs"]
pub mod decode;
#[path = "../../src/dlna.rs"]
pub mod dlna;
pub mod downloads;
pub mod downloads_page;
#[path = "../../src/dr.rs"]
pub mod dr;
#[path = "../../src/dsd.rs"]
pub mod dsd;
#[path = "../../src/dst.rs"]
pub mod dst;
pub mod edit;
#[path = "../../src/effect.rs"]
pub mod effect;
#[path = "../../src/eq.rs"]
pub mod eq;
#[path = "../../src/files.rs"]
pub mod files;
pub mod folders;
pub mod icons;
pub mod lan;
#[path = "../../src/lastfm.rs"]
pub mod lastfm;
#[path = "../../src/library.rs"]
pub mod library;
pub mod limits;
#[path = "../../src/link.rs"]
pub mod link;
#[path = "../../src/listens.rs"]
pub mod listens;
pub mod lists;
pub mod lists_page;
#[path = "../../src/log.rs"]
pub mod log;
#[path = "../../src/loudness.rs"]
pub mod loudness;
pub mod lyrics;
#[path = "../../src/meter.rs"]
pub mod meter;
#[path = "../../src/onward.rs"]
pub mod onward;
#[path = "../../src/origin.rs"]
pub mod origin;
#[path = "../../src/output.rs"]
pub mod output;
pub mod outs;
pub mod pages;
#[path = "../../src/party.rs"]
pub mod party;
pub mod pc;
#[path = "../../src/player.rs"]
pub mod player;
#[path = "../../src/qobuz.rs"]
pub mod qobuz;
#[path = "../../src/qr.rs"]
pub mod qr;
#[path = "../../src/queue.rs"]
pub mod queue;
#[path = "../../src/reach.rs"]
pub mod reach;
pub mod recap;
#[path = "../../src/resample.rs"]
pub mod resample;
#[path = "../../src/rip.rs"]
pub mod rip;
#[path = "../../src/room.rs"]
pub mod room;
#[path = "../../src/sacd.rs"]
pub mod sacd;
#[path = "../../src/servers.rs"]
pub mod servers;
pub mod servers_page;
#[path = "../../src/shape.rs"]
pub mod shape;
#[path = "../../src/signal.rs"]
pub mod signal;
#[path = "../../src/sleep.rs"]
pub mod sleep;
#[path = "../../src/smart.rs"]
pub mod smart;
pub mod smb;
pub mod social;
pub mod som;
#[path = "../../src/sound.rs"]
pub mod sound;
#[path = "../../src/source.rs"]
pub mod source;
#[path = "../../src/speakers.rs"]
pub mod speakers;
#[path = "../../src/spectrum.rs"]
pub mod spectrum;
pub mod store;
#[path = "../../src/streaming.rs"]
pub mod streaming;
pub mod streaming_page;
#[path = "../../src/sync.rs"]
pub mod sync;
pub mod tags;
#[path = "../../src/theme.rs"]
pub mod theme;
#[path = "../../src/tidal.rs"]
pub mod tidal;
pub mod touch;
pub mod tuning;
#[path = "../../src/twins.rs"]
pub mod twins;
pub mod twins_page;
pub mod usb;
pub mod vault;
pub mod web;
#[path = "../../src/widgets.rs"]
pub mod widgets;
#[path = "../../src/words.rs"]
pub mod words;

use android_activity::AndroidApp;
use eframe::{EframeWinitApplication, UserEvent};
use std::path::{Path, PathBuf};
use std::sync::Once;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::android::EventLoopBuilderExtAndroid;
use winit::window::WindowId;

/// Called by android-activity on a thread of its own, each time the activity is made, and left when
/// it is destroyed. The player and its keeper in `bridge.rs` go on from one to the next: the music
/// does not stop when the app leaves the recent apps.
#[unsafe(no_mangle)]
fn android_main(android: AndroidApp) {
    let dir = android
        .internal_data_path()
        .unwrap_or_else(|| "/data/local/tmp/sixhz".into());
    start_log(&dir);
    behind::screens(true);
    if let Err(e) = screens(android, dir) {
        log::write(&format!("could not open the window: {e}"));
    }
    bridge::screens_gone();
    behind::screens(false);
}

pub fn start_log(dir: &Path) {
    static LOG: Once = Once::new();
    LOG.call_once(|| log::start(dir.to_path_buf()));
}

fn screens(android: AndroidApp, dir: PathBuf) -> Result<(), winit::error::EventLoopError> {
    let events = EventLoop::<UserEvent>::with_user_event()
        .with_android_app(android)
        .build()?;
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let app = eframe::create_native(
        "sixhz",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, dir)))),
        &events,
    );
    events.run_app(&mut Screens(app))
}

/// eframe, except for what it does at the end: it asks for the window, which Android has already
/// taken away by then. [`app::App`] saves what it must when it is dropped.
struct Screens<'a>(EframeWinitApplication<'a>);

impl ApplicationHandler<UserEvent> for Screens<'_> {
    fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
        self.0.new_events(events, cause);
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        self.0.resumed(events);
    }

    fn user_event(&mut self, events: &ActiveEventLoop, event: UserEvent) {
        self.0.user_event(events, event);
    }

    fn window_event(&mut self, events: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.0.window_event(events, id, event);
    }

    fn device_event(&mut self, events: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        self.0.device_event(events, id, event);
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        self.0.about_to_wait(events);
    }

    fn suspended(&mut self, events: &ActiveEventLoop) {
        self.0.suspended(events);
    }

    fn memory_warning(&mut self, events: &ActiveEventLoop) {
        self.0.memory_warning(events);
    }
}
