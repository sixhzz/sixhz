//! "Modo jogo": turns the music down while someone talks in the voice chat of Discord. It only
//! reads how loud Discord plays, from the meter Windows has for each program: the voices themselves
//! are never heard nor kept. Only in the advanced mode.

use crate::app::App;
use crate::pages::chip;
use crate::player::Shared;
use crate::widgets::*;
use eframe::egui::{Label, RichText, Ui};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use wasapi::{AudioMeterInformation, DeviceEnumerator, Direction, SessionState};

/// The programs of Discord: the usual one and those that get news first.
const PROGRAMS: [&str; 3] = ["discord.exe", "discordptb.exe", "discordcanary.exe"];
/// How much of the position of the volume is left.
const PARTS: [(u8, &str); 3] = [(75, "Um pouco"), (60, "Bastante"), (40, "Quase tudo")];
/// Softer than this is the noise of a room, about 40 dB below the loudest.
const TALK: f32 = 0.01;
/// How long the music waits after the last word, so that it does not come back between two.
const HOLD: Duration = Duration::from_millis(900);
/// How often the meters are read, and how often new ones are looked for.
const STEP: Duration = Duration::from_millis(40);
const LOOK: Duration = Duration::from_secs(2);
/// How long the way down and the way up take.
const DOWN: f32 = 0.16;
const UP: f32 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub on: bool,
    /// In percent of the volume.
    pub to: u8,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { on: false, to: 60 }
    }
}

/// Follows how loud the voices are, and says how much of the volume is left.
struct Follower {
    /// The position of the volume while someone talks, and that of now.
    to: f32,
    now: f32,
    last: Option<Instant>,
}

impl Follower {
    fn new(to: u8) -> Follower {
        Follower {
            to: f32::from(to.min(100)) / 100.0,
            now: 1.0,
            last: None,
        }
    }

    /// The gain, the cube of the position as everywhere, after `passed`.
    fn next(&mut self, peak: f32, now: Instant, passed: Duration) -> f32 {
        if peak > TALK {
            self.last = Some(now);
        }
        let talks = self.last.is_some_and(|t| now.duration_since(t) < HOLD);
        let whole = 1.0 - self.to;
        let part = passed.as_secs_f32();
        self.now = if talks {
            (self.now - whole * part / DOWN).max(self.to)
        } else {
            (self.now + whole * part / UP).min(1.0)
        };
        self.now.powi(3)
    }
}

/// The name of the file of a program, in small letters.
fn program(id: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let mut path = [0u16; 1024];
    let mut long = path.len() as u32;
    // SAFETY: the handle is checked and closed, and `long` is the length of `path`.
    let known = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut long);
        CloseHandle(process);
        known != 0
    };
    let path = String::from_utf16_lossy(&path[..long as usize]);
    let name = path.rsplit('\\').next()?.to_lowercase();
    known.then_some(name)
}

/// The meters of the sound that programs with these names play now, on every output.
fn meters(names: &[&str]) -> anyhow::Result<Vec<AudioMeterInformation>> {
    let mut found = Vec::new();
    let all = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    for i in 0..all.get_nbr_devices()? {
        // One that goes away meanwhile does not take the others with it.
        let sessions = (all.get_device_at_index(i))
            .and_then(|d| d.get_iaudiosessionmanager())
            .and_then(|m| m.get_audiosessionenumerator());
        let Ok(sessions) = sessions else { continue };
        for session in (&sessions).into_iter().flatten() {
            let ends = session.get_state().ok() == Some(SessionState::Expired);
            let name = session.get_process_id().ok().and_then(program);
            if !ends
                && name.is_some_and(|n| names.contains(&n.as_str()))
                && let Ok(meter) = session.get_audiometerinformation()
            {
                found.push(meter);
            }
        }
    }
    Ok(found)
}

fn listen(shared: &Shared, to: u8, quit: &AtomicBool) {
    let _ = wasapi::initialize_mta();
    let mut follower = Follower::new(to);
    let mut found = Vec::new();
    let mut looked: Option<Instant> = None;
    let mut before = Instant::now();
    while !quit.load(Relaxed) {
        if shared.paused.load(Relaxed) {
            // Nothing to turn down.
            std::thread::sleep(STEP * 5);
            before = Instant::now();
            continue;
        }
        if looked.is_none_or(|t| t.elapsed() > LOOK) {
            found = meters(&PROGRAMS).unwrap_or_default();
            looked = Some(Instant::now());
        }
        let peaks = found.iter().filter_map(|m| m.get_peak_value().ok());
        let peak = peaks.fold(0.0, f32::max);
        let now = Instant::now();
        shared.set_duck(follower.next(peak, now, now - before));
        before = now;
        std::thread::sleep(STEP);
    }
}

/// The thread that listens, while it is wanted.
struct Ear {
    saved: Saved,
    quit: Arc<AtomicBool>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.quit.store(true, Relaxed);
    }
}

#[derive(Default)]
pub struct Game {
    ear: Option<Ear>,
}

pub fn tick(app: &mut App) {
    let wanted = Some(app.settings.game).filter(|s| s.on && !app.settings.basic);
    if app.game.ear.as_ref().map(|e| e.saved) == wanted {
        return;
    }
    app.game.ear = None;
    app.player.set_ducks(wanted.is_some());
    let Some(saved) = wanted else { return };
    let quit = Arc::new(AtomicBool::new(false));
    let (shared, stop) = (app.player.shared(), quit.clone());
    // The tests do not listen to the programs of whoever runs them.
    if !cfg!(test) {
        let spawned = std::thread::Builder::new()
            .name("voice chat".into())
            .spawn(move || {
                listen(&shared, saved.to, &stop);
                // One that takes its place sets it anew right after.
                shared.set_duck(1.0);
            });
        if let Err(e) = spawned {
            crate::log::write(&format!("could not listen to the voice chat: {e}"));
        }
    }
    app.game.ear = Some(Ear { saved, quit });
}

pub fn settings(app: &mut App, ui: &mut Ui) {
    topic(ui, "Modo jogo");
    let mut new = app.settings.game;
    ui.checkbox(
        &mut new.on,
        "Abaixar a música quando alguém falar no Discord",
    );
    if new.on {
        ui.horizontal_wrapped(|ui| {
            ui.label("Abaixar");
            for (to, name) in PARTS {
                if chip(ui, new.to == to, name).clicked() {
                    new.to = to;
                }
            }
        });
    }
    let text = "A música volta sozinha quando a pessoa para de falar. O sixhz só vê o nível do \
                som do Discord, não ouve nem grava a conversa. Os avisos do Discord também contam. \
                No modo exclusivo, o Discord precisa tocar em outra saída.";
    ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    if new != app.settings.game {
        app.settings.game = new;
        app.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_music_goes_down_with_a_voice_and_comes_back_after_it() {
        let start = Instant::now();
        let mut f = Follower::new(60);
        let mut at = Duration::ZERO;
        let mut run = |f: &mut Follower, peak: f32, millis: u64| {
            let mut gain = 1.0;
            for _ in 0..millis / 40 {
                at += STEP;
                gain = f.next(peak, start + at, STEP);
                assert!((0.0..=1.0).contains(&gain));
            }
            gain
        };
        // Silence, and the noise of a room.
        assert_eq!(run(&mut f, 0.0, 400), 1.0);
        assert_eq!(run(&mut f, 0.005, 400), 1.0);
        let low = 0.6f32.powi(3);
        let talks = run(&mut f, 0.3, 200);
        assert!((talks - low).abs() < 1e-5, "{talks}");
        // It stays down between two words, and is back after about two seconds.
        assert!((run(&mut f, 0.0, 600) - low).abs() < 1e-5);
        assert!(run(&mut f, 0.3, 40) <= low + 1e-5);
        let half = run(&mut f, 0.0, 1300);
        assert!(half > low && half < 1.0, "{half}");
        assert_eq!(run(&mut f, 0.0, 800), 1.0);
    }

    #[test]
    fn this_program_has_a_name() {
        let name = program(std::process::id()).unwrap();
        assert!(
            name.starts_with("sixhz") && name.ends_with(".exe"),
            "{name}"
        );
        assert_eq!(program(0), None);
    }

    /// Reads the real meters of Windows. Plays nothing.
    #[test]
    #[ignore = "needs a sound card"]
    fn the_meters_of_discord_can_be_read() {
        let _ = wasapi::initialize_mta();
        let found = meters(&PROGRAMS).unwrap();
        for meter in &found {
            let peak = meter.get_peak_value().unwrap();
            println!("Discord: {peak}");
            assert!((0.0..=1.0).contains(&peak));
        }
        println!("{} sessions", found.len());
    }
}
