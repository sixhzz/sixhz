// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod airplay;
mod analysis;
mod app;
mod blend;
mod blocks;
mod card;
mod cast;
mod cast_media;
// The phone's side of the remote control, and more of the phone below that needs no Android: built
// here to be tested, the first against the real server.
#[cfg(test)]
mod client;
#[cfg(test)]
#[path = "../android/src/codec.rs"]
mod codec;
mod convert;
mod convert_page;
mod cover_url;
mod covers;
mod crossfeed;
mod cue;
mod decode;
mod details;
mod discord;
mod dlna;
mod dr;
mod dsd;
mod dst;
mod effect;
mod eq;
mod eq_page;
mod files;
mod game;
mod hotkeys;
mod lan;
mod lastfm;
mod library;
#[cfg(test)]
#[path = "../android/src/limits.rs"]
mod limits;
mod link;
mod listens;
mod log;
mod loudness;
mod lyrics;
mod meter;
mod mini;
mod onward;
mod open;
mod organize;
mod origin;
mod output;
#[cfg(test)]
#[path = "../android/src/outs.rs"]
mod outs;
mod pages;
mod party;
mod player;
mod qobuz;
mod qr;
mod queue;
mod reach;
mod recap;
mod remote;
mod resample;
mod rip;
mod room;
mod room_page;
mod rules;
mod sacd;
mod servers;
mod servers_page;
mod shape;
mod shape_page;
mod signal;
mod sleep;
mod smart;
mod smart_page;
#[cfg(test)]
#[path = "../android/src/smb.rs"]
mod smb;
mod social;
mod sound;
mod source;
mod speakers;
mod spectrum;
mod store;
mod streaming;
mod sync;
mod sync_pc;
#[cfg(test)]
#[path = "../android/src/tags.rs"]
mod tags;
mod taskbar;
mod theme;
mod tidal;
#[cfg(test)]
#[path = "../android/src/tuning.rs"]
mod tuning;
mod twins;
mod twins_page;
#[cfg(test)]
mod ui_tests;
mod vault;
mod verify;
mod vibe;
mod web;
mod widgets;
mod window;
mod words;

use eframe::egui::ViewportBuilder;
use store::Store;

fn main() -> eframe::Result {
    log::start(Store::folder());
    // Test data gets its own title, so it is never mistaken for the real window.
    let title = match Store::test_folder() {
        Some(_) => "sixhz (teste)",
        None => "sixhz",
    };
    let paths = open::arguments(std::env::args_os().skip(1));
    if !paths.is_empty() {
        // If this fails the folder cannot be used, which is reported below.
        let _ = open::leave(&Store::folder(), &paths);
    }
    let store = match Store::open(Store::folder()) {
        Ok(Some(store)) => store,
        Ok(None) => {
            open::wake(&Store::folder());
            show_running(title);
            return Ok(());
        }
        Err(e) => {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("sixhz")
                .set_description(format!(
                    "Não foi possível usar a pasta {}: {e}",
                    Store::folder().display()
                ))
                .show();
            return Ok(());
        }
    };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(title)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/sixhz.png"))
                    .expect("the icon is a valid PNG"),
            )
            .with_inner_size(window::USUAL)
            .with_min_inner_size(window::SMALLEST),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let result = eframe::run_native(
        "sixhz",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, store)))),
    );
    if let Err(e) = &result {
        log::write(&format!("could not open the window: {e}"));
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("sixhz")
            .set_description(format!(
                "Não foi possível abrir a janela do sixhz. Atualizar o driver da placa de vídeo \
                 pode resolver.\n\nO erro foi: {e}\n\nOs detalhes estão em {}",
                log::path(&Store::folder()).display()
            ))
            .show();
    }
    result
}

/// Brings the window of the copy that is already running to the front.
fn show_running(title: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    // The class name keeps an Explorer window of a folder called "sixhz" from matching.
    let (class, title) = (wide("Window Class"), wide(title));
    // SAFETY: both strings end in zero and outlive the call; the handle is checked before use,
    // and these functions accept a window that has closed in the meantime.
    unsafe {
        let window = FindWindowW(class.as_ptr(), title.as_ptr());
        if !window.is_null() {
            if IsIconic(window) != 0 {
                ShowWindow(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
        }
    }
}
