//! sixhz for Android. The player, the decoders, the equalizer, the library and the look are the
//! Windows app's own files, compiled here from `../src`; this crate adds the phone's screens, its
//! sound output (AAudio, in `aaudio.rs`, or straight to a USB DAC, in `usb.rs`), the client of the
//! PC's library and the bridge to the Java part, which keeps the music going with the screen off.
//!
//! The modules are public so that what the phone does not use of the shared files is not taken for
//! dead code.

#[path = "../../src/analysis.rs"]
pub mod analysis;
pub mod app;
pub mod bridge;
pub mod cast;
#[path = "../../src/client.rs"]
pub mod client;
#[path = "../../src/covers.rs"]
pub mod covers;
#[path = "../../src/crossfeed.rs"]
pub mod crossfeed;
#[path = "../../src/decode.rs"]
pub mod decode;
#[path = "../../src/dr.rs"]
pub mod dr;
#[path = "../../src/eq.rs"]
pub mod eq;
#[path = "../../src/files.rs"]
pub mod files;
pub mod icons;
#[path = "../../src/library.rs"]
pub mod library;
#[path = "../../src/link.rs"]
pub mod link;
#[path = "../../src/listens.rs"]
pub mod listens;
#[path = "../../src/log.rs"]
pub mod log;
#[path = "../../src/loudness.rs"]
pub mod loudness;
#[path = "../../src/meter.rs"]
pub mod meter;
#[path = "../../src/output.rs"]
pub mod output;
pub mod outs;
pub mod pages;
pub mod pc;
#[path = "../../src/player.rs"]
pub mod player;
#[path = "../../src/queue.rs"]
pub mod queue;
#[path = "../../src/resample.rs"]
pub mod resample;
#[path = "../../src/signal.rs"]
pub mod signal;
#[path = "../../src/sleep.rs"]
pub mod sleep;
pub mod som;
#[path = "../../src/sound.rs"]
pub mod sound;
#[path = "../../src/source.rs"]
pub mod source;
pub mod store;
#[path = "../../src/theme.rs"]
pub mod theme;
pub mod touch;
pub mod tuning;
pub mod usb;
#[path = "../../src/widgets.rs"]
pub mod widgets;

use android_activity::AndroidApp;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// Called by android-activity on a thread of its own, each time the activity is made.
#[unsafe(no_mangle)]
fn android_main(android: AndroidApp) {
    // The window system can start only once in a process. An activity made again while the music
    // went on, which Android rarely does, asks for a fresh start instead.
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, SeqCst) {
        bridge::start_over();
        return;
    }
    let dir = android
        .internal_data_path()
        .unwrap_or_else(|| "/data/local/tmp/sixhz".into());
    log::start(dir.clone());
    let options = eframe::NativeOptions {
        android_app: Some(android),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let result = eframe::run_native(
        "sixhz",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, dir)))),
    );
    if let Err(e) = result {
        log::write(&format!("could not open the window: {e}"));
    }
}
