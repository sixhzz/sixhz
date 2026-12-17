//! The app without its screens: what a widget, the buttons of headphones or a car start when
//! Android had closed it. It is the same [`App`] with nothing to draw on, so that every setting
//! and every limit of the volume is applied as always. It gives way when the screens open, which
//! go on with the same player.

use crate::app::App;
use crate::bridge;
use eframe::egui::Context;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Default)]
struct Behind {
    /// There are screens, or they are about to open.
    screens: bool,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

static BEHIND: Mutex<Behind> = Mutex::new(Behind {
    screens: false,
    running: None,
});

pub fn start(dir: PathBuf) {
    let mut behind = BEHIND.lock().unwrap_or_else(|e| e.into_inner());
    if behind.screens || behind.running.is_some() || bridge::has_player() {
        return;
    }
    crate::start_log(&dir);
    let stop = Arc::new(AtomicBool::new(false));
    let told = stop.clone();
    let thread = std::thread::Builder::new()
        .name("behind".into())
        .spawn(move || run(dir, &told));
    behind.running = thread.ok().map(|t| (stop, t));
}

fn run(dir: PathBuf, stop: &AtomicBool) {
    let ctx = Context::default();
    let mut app = App::start(&ctx, dir);
    while !stop.load(SeqCst) {
        app.tick(&ctx);
        for _ in 0..10 {
            if !stop.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// The screens open, after this ends and saved what it must, or they closed.
pub fn screens(open: bool) {
    let running = {
        let mut behind = BEHIND.lock().unwrap_or_else(|e| e.into_inner());
        behind.screens = open;
        behind.running.take()
    };
    if let Some((stop, thread)) = running {
        stop.store(true, SeqCst);
        let _ = thread.join();
    }
}
