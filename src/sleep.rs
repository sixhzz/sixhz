//! The sleep timer: stops the music after a while, or where a track or an album ends. It lives
//! only as long as the app runs.

use crate::app::App;
use crate::library::Track;
use crate::loudness::album_in_order;
use crate::player::Player;
use crate::widgets::{body, icon, icon_button, theme};
use eframe::egui::{self, Context, RichText, Ui};
use std::time::{Duration, Instant};

/// How long the sound takes to fade out before a timer set in minutes stops it.
pub const FADE: Duration = Duration::from_secs(30);

pub const FIRED: &str = "O timer pausou a música";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Timer {
    /// Stops at this moment.
    At(Instant),
    /// Stops where the track playing ends.
    Track,
    /// Stops where the album playing in order ends.
    Album,
}

#[derive(Clone, Copy, Default)]
pub struct Sleep {
    timer: Option<Timer>,
    /// [`Player::ended`] when the timer was set: the queue stopping shows as a change.
    ended: u64,
}

impl Sleep {
    #[cfg(target_os = "android")]
    pub const fn new() -> Sleep {
        Sleep {
            timer: None,
            ended: 0,
        }
    }

    pub fn set(&mut self, timer: Timer, ended: u64) {
        (self.timer, self.ended) = (Some(timer), ended);
    }

    pub fn cancel(&mut self) {
        self.timer = None;
    }

    pub fn timer(&self) -> Option<Timer> {
        self.timer
    }

    /// The time left, for a timer set in minutes.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        match self.timer? {
            Timer::At(end) => Some(end.saturating_duration_since(now)),
            _ => None,
        }
    }

    /// When the sound has faded out completely.
    pub fn fade_end(&self) -> Option<Instant> {
        match self.timer? {
            Timer::At(end) => Some(end),
            _ => None,
        }
    }

    /// True when the timer must stop the music. `ended` is [`Player::ended`].
    pub fn due(&self, now: Instant, ended: u64) -> bool {
        match self.timer {
            Some(Timer::At(end)) => now >= end,
            Some(_) => ended != self.ended,
            None => false,
        }
    }

    /// The queue ends where the timer stops it, so nothing must be added to keep it going.
    pub fn ends_the_queue(&self) -> bool {
        matches!(self.timer, Some(Timer::Track | Timer::Album))
    }

    /// The name of the button, which says what the timer will do.
    pub fn hint(&self, now: Instant) -> String {
        match self.timer {
            None => "Timer para dormir".into(),
            Some(Timer::At(end)) => {
                let minutes = end.saturating_duration_since(now).as_secs().div_ceil(60);
                format!("Para em {} min", minutes.max(1))
            }
            Some(Timer::Track) => "Para no fim desta música".into(),
            Some(Timer::Album) => "Para no fim do álbum".into(),
        }
    }
}

/// What is left of the volume `left` before the end: the cube, like the volume slider, so that
/// the sound gets softer at an even pace to the ear.
pub fn fade_gain(left: Duration) -> f64 {
    let part = (left.as_secs_f64() / FADE.as_secs_f64()).min(1.0);
    part.powi(3)
}

/// The last track of the album that `at` plays in order, if it does.
fn album_end(tracks: &[&Track], at: usize) -> Option<usize> {
    if !album_in_order(tracks, at) {
        return None;
    }
    let mut end = at;
    // With only the two of them, it asks whether the second follows the first.
    while end + 1 < tracks.len() && album_in_order(&tracks[end..end + 2], 0) {
        end += 1;
    }
    Some(end)
}

/// The queue entry that ends the album playing in order now.
fn album_end_entry(player: &Player) -> Option<u64> {
    let current = player.current()?.uid;
    if player.shuffle() {
        return None;
    }
    let entries = player.entries();
    let at = entries.iter().position(|e| e.uid == current)?;
    let tracks: Vec<&Track> = entries.iter().map(|e| &*e.track).collect();
    album_end(&tracks, at).map(|i| entries[i].uid)
}

/// Where the queue must end for `timer`. It follows the listener to another track or album.
fn end_point(player: &Player, timer: Option<Timer>) -> Option<u64> {
    match timer? {
        Timer::At(_) => None,
        Timer::Track => Some(player.current()?.uid),
        Timer::Album => album_end_entry(player).or(Some(player.current()?.uid)),
    }
}

/// Follows the timer, also while the window is minimized. Returns what the listener is told.
pub fn tick(app: &mut App, ctx: &Context) -> Option<&'static str> {
    let now = Instant::now();
    let timer = app.sleep.timer();
    if let Some(timer) = timer
        && app.sleep.due(now, app.player.ended())
    {
        return fire(app, timer);
    }
    app.player.set_end_after(end_point(&app.player, timer));
    if let Some(left) = app.sleep.remaining(now) {
        ctx.request_repaint_after(left.min(Duration::from_secs(1)));
    }
    None
}

fn fire(app: &mut App, timer: Timer) -> Option<&'static str> {
    app.sleep.cancel();
    if let Timer::At(_) = timer {
        let playing = app.player.is_playing();
        // Faded out by now. It stays silent until the music is played again.
        app.player.pause();
        return playing.then_some(FIRED);
    }
    let end = app.player.end_after();
    app.player.set_end_after(None);
    if let Some(uid) = end.filter(|&u| app.player.current().is_some_and(|e| e.uid == u)) {
        app.player.cue_after(uid);
    }
    Some(FIRED)
}

#[derive(Clone, Copy)]
pub enum Choice {
    Minutes(u64),
    Track,
    Album,
    Off,
}

pub fn choose(app: &mut App, choice: Choice, now: Instant) {
    let ended = app.player.ended();
    match choice {
        Choice::Minutes(m) => {
            let end = now + Duration::from_secs(m * 60);
            app.sleep.set(Timer::At(end), ended);
        }
        Choice::Track => app.sleep.set(Timer::Track, ended),
        Choice::Album => app.sleep.set(Timer::Album, ended),
        Choice::Off => app.sleep.cancel(),
    }
    app.player.fade_out(app.sleep.fade_end());
    app.player
        .set_end_after(end_point(&app.player, app.sleep.timer()));
}

/// The moon in the player bar and its menu.
pub fn button(app: &mut App, ui: &mut Ui) {
    let ink = if app.sleep.timer().is_some() {
        theme().accent
    } else {
        theme().muted
    };
    let hint = app.sleep.hint(Instant::now());
    let response = icon_button(ui, icon::MOON, 15.0, ink, &hint);
    egui::Popup::menu(&response).show(|ui| menu(app, ui, "Parar de tocar"));
}

/// The choices of the timer under `title`, in the menu of the moon or of a small player bar.
pub fn menu(app: &mut App, ui: &mut Ui, title: &str) {
    let now = Instant::now();
    ui.set_min_width(170.0);
    let title = RichText::new(title).font(body(12.0));
    ui.label(title.color(theme().muted));
    let times = [
        ("Em 15 min", 15),
        ("Em 30 min", 30),
        ("Em 45 min", 45),
        ("Em 1 hora", 60),
    ];
    let mut chosen = None;
    for (label, minutes) in times {
        if ui.button(label).clicked() {
            chosen = Some(Choice::Minutes(minutes));
        }
    }
    if app.player.current().is_some() && ui.button("No fim desta música").clicked() {
        chosen = Some(Choice::Track);
    }
    if album_end_entry(&app.player).is_some() && ui.button("No fim do álbum").clicked() {
        chosen = Some(Choice::Album);
    }
    if app.sleep.timer().is_some() {
        ui.separator();
        if ui.button("Desligar timer").clicked() {
            chosen = Some(Choice::Off);
        }
    }
    if let Some(choice) = chosen {
        choose(app, choice, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_in_minutes_counts_down_and_fires_on_time() {
        let start = Instant::now();
        let mut sleep = Sleep::default();
        assert_eq!(sleep.hint(start), "Timer para dormir");
        assert!(!sleep.due(start, 0));
        sleep.set(Timer::At(start + Duration::from_secs(15 * 60)), 0);
        let at = |secs| start + Duration::from_secs_f64(secs);
        assert_eq!(sleep.remaining(at(300.0)), Some(Duration::from_secs(600)));
        assert_eq!(sleep.hint(start), "Para em 15 min");
        assert_eq!(sleep.hint(at(7.0 * 60.0 + 20.0)), "Para em 8 min");
        assert_eq!(sleep.hint(at(899.5)), "Para em 1 min");
        assert!(!sleep.due(at(899.9), 0));
        assert!(sleep.due(at(900.0), 0));
        // A stop at the end of the queue means nothing to it.
        assert!(!sleep.due(at(10.0), 1));
        assert!(!sleep.ends_the_queue());
        assert_eq!(sleep.fade_end(), Some(at(900.0)));

        sleep.cancel();
        assert_eq!((sleep.timer(), sleep.remaining(start)), (None, None));
        assert!(!sleep.due(at(1000.0), 0));
        assert_eq!(sleep.fade_end(), None);
    }

    #[test]
    fn a_timer_at_the_end_of_a_track_fires_when_the_queue_stops() {
        let mut sleep = Sleep::default();
        for timer in [Timer::Track, Timer::Album] {
            sleep.set(timer, 3);
            let later = Instant::now() + Duration::from_secs(24 * 3600);
            assert!(!sleep.due(later, 3), "{timer:?}");
            assert!(sleep.due(Instant::now(), 4));
            assert!(sleep.ends_the_queue());
            assert_eq!((sleep.remaining(later), sleep.fade_end()), (None, None));
        }
        assert_eq!(sleep.hint(Instant::now()), "Para no fim do álbum");
    }

    #[test]
    fn the_fade_glides_from_full_volume_to_silence() {
        assert_eq!(fade_gain(Duration::from_secs(3600)), 1.0);
        assert_eq!(fade_gain(FADE), 1.0);
        assert_eq!(fade_gain(FADE / 2), 0.125);
        assert_eq!(fade_gain(Duration::ZERO), 0.0);
        // One step for each tenth of a second, as the output gets it: none of them is a jump.
        let steps: Vec<f64> = (0..=300)
            .rev()
            .map(|t| fade_gain(Duration::from_millis(t * 100)))
            .collect();
        assert!(
            steps
                .windows(2)
                .all(|w| w[1] <= w[0] && w[0] - w[1] < 0.011)
        );
    }

    fn track(album: &str, number: u32) -> Track {
        Track {
            album: album.into(),
            number,
            ..Default::default()
        }
    }

    #[test]
    fn an_album_ends_at_its_last_track_in_order() {
        let tracks = [
            track("Mar", 1),
            track("Mar", 2),
            track("Mar", 3),
            track("Rio", 1),
            track("Rio", 2),
            track("Solta", 4),
        ];
        let all: Vec<&Track> = tracks.iter().collect();
        assert_eq!(album_end(&all, 0), Some(2));
        assert_eq!(album_end(&all, 2), Some(2));
        assert_eq!(album_end(&all, 3), Some(4));
        assert_eq!(album_end(&all, 5), None, "a single track is not an album");
        let shuffled = [&tracks[2], &tracks[0], &tracks[4]];
        assert_eq!(album_end(&shuffled, 0), None);
    }
}
