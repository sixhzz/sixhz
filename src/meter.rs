//! How loud the sound that really goes to the device is: peak and RMS of each side over short
//! windows, and how often it clipped. The output thread measures into fixed-size fields and hands
//! the result over in atomics, so it never allocates, locks or waits for the interface.

use crate::widgets::*;
use eframe::egui::{self, Align2, Color32, Painter, Rect, Role, Sense, Ui, WidgetInfo, pos2, vec2};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::time::Duration;

/// About one frame of a meter on screen.
const WINDOW_SECONDS: f64 = 0.05;
/// The bottom of the scale in dBFS: anything quieter, silence included, shows here.
pub const FLOOR: f32 = -60.0;
/// How long the highest peak, and a clip, stay marked.
const HOLD_SECONDS: f64 = 1.5;

/// Peak and RMS of each side as amplitudes, 1.0 at full scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub peak: [f32; 2],
    pub rms: [f32; 2],
    /// Some sample of that side clipped.
    pub clipped: [bool; 2],
}

impl Reading {
    fn max(self, other: Reading) -> Reading {
        Reading {
            peak: [0, 1].map(|s| self.peak[s].max(other.peak[s])),
            rms: [0, 1].map(|s| self.rms[s].max(other.rms[s])),
            clipped: [0, 1].map(|s| self.clipped[s] || other.clipped[s]),
        }
    }

    pub fn is_silent(&self) -> bool {
        self.peak.iter().all(|&p| place(p) == 0.0)
    }
}

/// Handed from the output thread to the interface.
#[derive(Default)]
pub struct Readout {
    /// The bits of `f32` amplitudes.
    peak: [AtomicU32; 2],
    rms: [AtomicU32; 2],
    clipped: [AtomicBool; 2],
    /// The queue entry whose clipped samples are counted, and the count.
    uid: AtomicU64,
    clips: AtomicU64,
    off: AtomicBool,
}

impl Readout {
    pub fn read(&self) -> Reading {
        let f = |a: &AtomicU32| f32::from_bits(a.load(Relaxed));
        Reading {
            peak: [0, 1].map(|s| f(&self.peak[s])),
            rms: [0, 1].map(|s| f(&self.rms[s])),
            clipped: [0, 1].map(|s| self.clipped[s].load(Relaxed)),
        }
    }

    /// Nothing is measured while nobody looks.
    pub fn turn_off(&self, off: bool) {
        self.off.store(off, Relaxed);
        if off {
            self.rest();
        }
    }

    pub fn store(&self, r: Reading) {
        for s in 0..2 {
            self.peak[s].store(r.peak[s].to_bits(), Relaxed);
            self.rms[s].store(r.rms[s].to_bits(), Relaxed);
            self.clipped[s].store(r.clipped[s], Relaxed);
        }
    }

    /// Nothing goes to the device.
    pub fn rest(&self) {
        self.store(Reading::default());
    }

    /// Clipped samples of queue entry `uid`; none for any other.
    pub fn clips(&self, uid: u64) -> u64 {
        if self.uid.load(Acquire) == uid {
            self.clips.load(Relaxed)
        } else {
            0
        }
    }

    /// Adds to the count of `uid`, which starts over when another entry plays.
    pub fn count(&self, uid: u64, clips: u64) {
        if self.uid.load(Relaxed) != uid {
            self.clips.store(0, Relaxed);
            self.uid.store(uid, Release);
        }
        if clips > 0 {
            self.clips.fetch_add(clips, Relaxed);
        }
    }
}

/// Measures in the output thread. It is `Copy`, so it cannot own memory: measuring never
/// allocates.
#[derive(Clone, Copy)]
pub struct Probe {
    channels: usize,
    /// Frames in a window.
    window: usize,
    /// Channel of the next sample.
    at: usize,
    /// Only the first ones are measured: the others are no part of the music.
    heard: usize,
    frames: usize,
    peak: [f32; 2],
    squares: [f64; 2],
    clipped: [bool; 2],
    /// Finished windows not handed over yet.
    done: Option<Reading>,
    uid: Option<u64>,
    clips: u64,
    /// Nobody looks at the meters: nothing is measured.
    off: bool,
}

impl Default for Probe {
    fn default() -> Self {
        Probe::new(44_100, 2)
    }
}

impl Probe {
    pub fn new(rate: u32, channels: u16) -> Probe {
        Probe {
            channels: usize::from(channels.max(1)),
            window: ((f64::from(rate) * WINDOW_SECONDS) as usize).max(1),
            at: 0,
            heard: usize::from(channels.max(1)),
            frames: 0,
            peak: [0.0; 2],
            squares: [0.0; 2],
            clipped: [false; 2],
            done: None,
            uid: None,
            clips: 0,
            off: false,
        }
    }

    /// How many channels the next frames have, and how many of them are measured.
    pub fn hear(&mut self, channels: usize, heard: usize) {
        (self.channels, self.heard) = (channels.max(1), heard.max(1));
    }

    /// One sample, 1.0 at full scale, in the order of the frames.
    #[inline]
    pub fn add(&mut self, value: f32, clipped: bool) {
        if self.off {
            return;
        }
        // Odd channels count as the right side, so that surround folds into two bars.
        let side = self.at & 1;
        if self.at < self.heard {
            self.peak[side] = self.peak[side].max(value.abs());
            self.squares[side] += f64::from(value) * f64::from(value);
            self.clipped[side] |= clipped;
            self.clips += u64::from(clipped);
        }
        self.at += 1;
        if self.at == self.channels {
            self.at = 0;
            self.frames += 1;
            if self.frames == self.window {
                self.finish();
            }
        }
    }

    fn finish(&mut self) {
        let heard = self.channels.min(self.heard);
        let per_frame = [heard.div_ceil(2), heard / 2];
        let mut r = Reading::default();
        for s in 0..2 {
            // A mono file shows the same on both sides.
            let from = if per_frame[s] == 0 { 0 } else { s };
            let samples = (per_frame[from] * self.frames) as f64;
            r.peak[s] = self.peak[from];
            r.rms[s] = (self.squares[from] / samples).sqrt() as f32;
            r.clipped[s] = self.clipped[from];
        }
        self.done = Some(self.done.map_or(r, |d| d.max(r)));
        (self.frames, self.peak, self.squares, self.clipped) = (0, [0.0; 2], [0.0; 2], [false; 2]);
    }

    /// Clips are counted for the queue entry that is being measured.
    pub fn track(&mut self, uid: u64, readout: &Readout) {
        self.off = readout.off.load(Relaxed);
        if self.uid != Some(uid) {
            self.publish(readout);
            self.uid = Some(uid);
        }
    }

    /// Hands what was measured to the interface.
    pub fn publish(&mut self, readout: &Readout) {
        if let Some(r) = self.done.take() {
            readout.store(r);
        }
        if let Some(uid) = self.uid {
            readout.count(uid, std::mem::take(&mut self.clips));
        }
    }
}

/// Decibels relative to full scale; silence is minus infinity.
pub fn dbfs(amplitude: f32) -> f32 {
    20.0 * amplitude.log10()
}

/// Where on the scale from [`FLOOR`] to 0 dBFS, from 0.0 to 1.0. Silence sits at the bottom.
pub fn place(amplitude: f32) -> f32 {
    ((dbfs(amplitude) - FLOOR) / -FLOOR).clamp(0.0, 1.0)
}

/// The highest recent peak and clip of each side, kept for a moment on screen.
#[derive(Clone, Copy, Default)]
pub struct Hold {
    peak: [f32; 2],
    since: [f64; 2],
    clipped_at: [Option<f64>; 2],
}

impl Hold {
    pub fn update(&mut self, r: &Reading, now: f64) {
        for s in 0..2 {
            if r.peak[s] >= self.peak[s] || now - self.since[s] > HOLD_SECONDS {
                self.peak[s] = r.peak[s];
                self.since[s] = now;
            }
            if r.clipped[s] {
                self.clipped_at[s] = Some(now);
            }
        }
    }

    pub fn clipped(&self, side: usize, now: f64) -> bool {
        self.clipped_at[side].is_some_and(|t| now - t <= HOLD_SECONDS)
    }

    /// Seconds until the next mark on screen goes away, if one is there.
    fn left(&self, now: f64) -> Option<f64> {
        let peaks = (0..2)
            .filter(|&s| place(self.peak[s]) > 0.0)
            .map(|s| self.since[s]);
        let clips = self.clipped_at.iter().flatten().copied();
        let ends = peaks.chain(clips).map(|t| t + HOLD_SECONDS - now);
        ends.filter(|&left| left >= 0.0).reduce(f64::min)
    }
}

fn red() -> Color32 {
    if theme().light {
        Color32::from_rgb(0xC6, 0x28, 0x28)
    } else {
        Color32::from_rgb(0xFF, 0x5F, 0x56)
    }
}

/// The part of `rect` from `from` to `to` along the scale: left to right, or bottom to top.
fn part(rect: Rect, from: f32, to: f32, upright: bool) -> Rect {
    if upright {
        let y = |f: f32| rect.bottom() - rect.height() * f;
        Rect::from_x_y_ranges(rect.x_range(), y(to)..=y(from))
    } else {
        let x = |f: f32| rect.left() + rect.width() * f;
        Rect::from_x_y_ranges(x(from)..=x(to), rect.y_range())
    }
}

/// RMS solid, peak lighter above it, and a mark at the held peak. Red after a clip.
fn side(
    painter: &Painter,
    rect: Rect,
    r: &Reading,
    hold: &Hold,
    s: usize,
    now: f64,
    upright: bool,
) {
    let ink = if hold.clipped(s, now) {
        red()
    } else {
        crate::signal::tone_color(crate::output::Tone::Clean)
    };
    painter.rect_filled(rect, 1.0, theme().line);
    let rms = place(r.rms[s]);
    let peak = place(r.peak[s]).max(rms);
    painter.rect_filled(
        part(rect, 0.0, peak, upright),
        1.0,
        ink.gamma_multiply(0.45),
    );
    painter.rect_filled(part(rect, 0.0, rms, upright), 1.0, ink);
    let held = place(hold.peak[s]);
    if held > 0.0 {
        let length = if upright { rect.height() } else { rect.width() };
        let mark = (2.0 / length).min(held);
        painter.rect_filled(part(rect, held - mark, held, upright), 0.0, ink);
    }
}

/// Says the loudest peak, for screen readers and tests.
fn describe(r: &Reading) -> String {
    if r.is_silent() {
        return "Nível na saída: sem som".into();
    }
    let peak = dbfs(r.peak[0].max(r.peak[1])).max(FLOOR);
    format!("Nível na saída: pico {:.0} dB", peak.min(0.0))
}

/// Keeps a meter on screen moving while it shows sound, and lets its marks fall after. Silence is
/// not redrawn: while music plays, the frames of the clock notice when sound comes back.
fn keep_moving(ui: &Ui, r: &Reading, hold: &Hold, now: f64) {
    if ui.input(|i| i.viewport().minimized == Some(true)) {
        return;
    }
    if !r.is_silent() {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    } else if let Some(left) = hold.left(now) {
        ui.ctx().request_repaint_after_secs(left as f32 + 0.05);
    }
}

fn held(ui: &Ui, id: egui::Id, r: &Reading, now: f64) -> Hold {
    ui.data_mut(|d| {
        let hold = d.get_temp_mut_or_default::<Hold>(id);
        hold.update(r, now);
        *hold
    })
}

/// Two thin bars, left over right, with a dBFS scale under them.
pub fn panel(ui: &mut Ui, r: Reading, clips: u64) {
    let now = ui.input(|i| i.time);
    let hold = held(ui, egui::Id::unique("output meter"), &r, now);
    ui.label(
        egui::RichText::new("Nível na saída")
            .color(theme().muted)
            .size(12.0),
    );
    ui.add_space(2.0);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
    let painter = ui.painter();
    let left = rect.left() + 14.0;
    for (s, letter) in ["E", "D"].into_iter().enumerate() {
        let top = rect.top() + s as f32 * 12.0;
        let bar = Rect::from_min_max(pos2(left, top), pos2(rect.right(), top + 7.0));
        let at = pos2(rect.left(), bar.center().y);
        painter.text(at, Align2::LEFT_CENTER, letter, body(10.0), theme().muted);
        side(painter, bar, &r, &hold, s, now, false);
    }
    for db in [-60.0, -40.0, -20.0, -10.0, -6.0, 0.0] {
        let x = left + (rect.right() - left) * (db - FLOOR) / -FLOOR;
        let align = match db {
            -60.0 => Align2::LEFT_TOP,
            0.0 => Align2::RIGHT_TOP,
            _ => Align2::CENTER_TOP,
        };
        let text = format!("{db:.0}");
        painter.text(
            pos2(x, rect.top() + 24.0),
            align,
            text,
            body(10.0),
            theme().muted,
        );
    }
    let label = describe(&r);
    response.widget_info(|| WidgetInfo::labeled(Role::Meter, true, &label));
    if clips > 0 {
        let times = if clips == 1 { "vez" } else { "vezes" };
        let text = format!("Clipou {} {times} nesta faixa.", thousands(clips));
        ui.label(egui::RichText::new(text).color(red()).size(13.0));
    }
    keep_moving(ui, &r, &hold, now);
}

/// Two upright bars beside the volume.
pub fn compact(ui: &mut Ui, r: Reading) {
    let now = ui.input(|i| i.time);
    let (rect, response) = ui.allocate_exact_size(vec2(9.0, 24.0), Sense::hover());
    let hold = held(ui, response.id, &r, now);
    for s in 0..2 {
        let x = rect.left() + s as f32 * 5.0;
        let bar = Rect::from_min_max(pos2(x, rect.top()), pos2(x + 4.0, rect.bottom()));
        side(ui.painter(), bar, &r, &hold, s, now, true);
    }
    let label = describe(&r);
    response.widget_info(|| WidgetInfo::labeled(Role::Meter, true, &label));
    keep_moving(ui, &r, &hold, now);
}

/// 12345 as "12.345".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    /// Feeds interleaved stereo frames and returns what was handed over.
    fn measure(
        rate: u32,
        channels: u16,
        samples: &[f32],
        clipped: impl Fn(f32) -> bool,
    ) -> Reading {
        let readout = Readout::default();
        let mut probe = Probe::new(rate, channels);
        for &v in samples {
            probe.add(v, clipped(v));
        }
        probe.publish(&readout);
        readout.read()
    }

    fn sine(frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = amplitude * (i as f32 * std::f32::consts::TAU * 1000.0 / 48_000.0).sin();
                [v, v]
            })
            .collect()
    }

    #[test]
    fn a_full_scale_sine_peaks_at_0_dbfs_with_rms_3_db_lower() {
        let r = measure(48_000, 2, &sine(2400, 1.0), |_| false);
        for s in 0..2 {
            assert!(dbfs(r.peak[s]).abs() < 0.01, "{}", dbfs(r.peak[s]));
            assert!((dbfs(r.rms[s]) + 3.01).abs() < 0.05, "{}", dbfs(r.rms[s]));
        }
        assert_eq!(place(r.peak[0]), 1.0);
    }

    #[test]
    fn silence_is_minus_infinity_and_shows_at_the_bottom() {
        let r = measure(48_000, 2, &vec![0.0; 2 * 2400], |_| false);
        assert_eq!(dbfs(r.peak[0]), f32::NEG_INFINITY);
        assert_eq!(place(r.peak[0]), 0.0);
        assert!(r.is_silent());
        assert_eq!(describe(&r), "Nível na saída: sem som");
        assert_eq!(place(10f32.powf(-30.0 / 20.0)), 0.5);
    }

    #[test]
    fn nothing_is_handed_over_before_a_window_is_full() {
        let r = measure(48_000, 2, &sine(2399, 1.0), |_| false);
        assert_eq!(r, Reading::default());
    }

    #[test]
    fn each_side_is_measured_on_its_own_and_mono_shows_on_both() {
        let left_only: Vec<f32> = (0..2400).flat_map(|_| [0.5, 0.0]).collect();
        let r = measure(48_000, 2, &left_only, |_| false);
        assert_eq!(r.peak, [0.5, 0.0]);
        let mono = measure(48_000, 1, &vec![0.25; 2400], |_| false);
        assert_eq!(mono.peak, [0.25, 0.25]);
        assert_eq!(mono.rms, [0.25, 0.25]);
    }

    #[test]
    fn clips_are_counted_per_queue_entry() {
        let readout = Readout::default();
        let mut probe = Probe::new(48_000, 2);
        probe.track(7, &readout);
        for v in sine(2400, 2.0) {
            let top = v.clamp(-1.0, 1.0);
            probe.add(top, top.abs() >= 1.0);
        }
        probe.publish(&readout);
        let clips = readout.clips(7);
        // A sine at twice full scale is beyond it a third of the time, on both sides.
        assert!((3000..3400).contains(&clips), "{clips}");
        assert!(readout.read().clipped == [true, true]);
        assert_eq!(readout.clips(8), 0);

        probe.track(8, &readout);
        probe.publish(&readout);
        assert_eq!(readout.clips(8), 0, "the next track starts over");
        assert_eq!(readout.clips(7), 0);
    }

    #[test]
    fn a_new_probe_keeps_the_count_of_the_track_playing() {
        let readout = Readout::default();
        readout.count(3, 5);
        let mut probe = Probe::default();
        probe.track(3, &readout);
        probe.publish(&readout);
        assert_eq!(readout.clips(3), 5);
    }

    #[test]
    fn the_probe_owns_no_memory() {
        // Only a type without heap memory can be `Copy`: measuring can never allocate.
        fn plain<T: Copy>() {}
        plain::<Probe>();
        plain::<Reading>();
    }

    #[test]
    fn a_peak_is_held_for_a_moment_and_then_falls() {
        let loud = Reading {
            peak: [1.0, 0.5],
            clipped: [true, false],
            ..Default::default()
        };
        let mut hold = Hold::default();
        hold.update(&loud, 0.0);
        hold.update(&Reading::default(), 1.0);
        assert_eq!(hold.peak, [1.0, 0.5]);
        assert!(hold.clipped(0, 1.0) && !hold.clipped(1, 1.0));
        hold.update(&Reading::default(), 1.6);
        assert_eq!(hold.peak, [0.0, 0.0]);
        assert!(!hold.clipped(0, 1.6));
    }

    #[test]
    fn the_panel_says_the_peak_and_how_often_it_clipped() {
        let fed = Reading {
            peak: [0.5, 1.0],
            rms: [0.25, 0.7],
            clipped: [false, true],
        };
        let mut h = Harness::new_ui(|ui| panel(ui, fed, 1234));
        h.run_steps(2);
        h.get_by_label("Nível na saída: pico 0 dB");
        h.get_by_label("Clipou 1.234 vezes nesta faixa.");

        let mut h = Harness::new_ui(|ui| panel(ui, Reading::default(), 0));
        h.run_steps(2);
        h.get_by_label("Nível na saída: sem som");
        assert!(h.query_by_label_contains("Clipou").is_none());
    }

    #[test]
    fn silence_is_drawn_once_and_a_falling_mark_once_more() {
        let loud = Reading {
            peak: [0.5, 0.25],
            rms: [0.2, 0.1],
            clipped: [true, false],
        };
        let mut hold = Hold::default();
        hold.update(&loud, 0.0);
        hold.update(&Reading::default(), 1.0);
        assert!((hold.left(1.0).unwrap() - 0.5).abs() < 1e-9);
        hold.update(&Reading::default(), 1.6);
        assert_eq!(hold.left(1.6), None);
        assert_eq!(Hold::default().left(5.0), None);

        let mut h = Harness::new_ui(|ui| compact(ui, Reading::default()));
        h.run_steps(3);
        assert!(!h.ctx.has_requested_repaint(), "silence asked for frames");
        let mut h = Harness::new_ui(|ui| compact(ui, loud));
        h.run_steps(3);
        assert!(
            h.ctx.has_requested_repaint(),
            "sound did not move the meter"
        );
    }
}
