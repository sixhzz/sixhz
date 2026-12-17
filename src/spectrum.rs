//! The spectrogram of a track: which frequencies it has, from its start to its end. The whole file
//! is decoded once, in the background, when the listener opens it.

use crate::decode::Source;
use crate::library::Track;
use crate::origin::{self, Found, Meter, Spectra, WINDOW};
use crate::source::Sources;
use crate::theme::theme;
use crate::widgets::{body, clock};
use eframe::egui::{
    self, Align2, Color32, ColorImage, Context, Rect, TextureHandle, TextureOptions, Ui, Vec2,
    pos2, vec2,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};

const COLUMNS: usize = 1000;
const ROWS: usize = 512;
/// The levels that the colours go over, in dB.
const FLOOR: f32 = -125.0;
const TOP: f32 = -25.0;

/// From silence to the loudest, the same in every theme.
const COLOURS: [[f32; 3]; 6] = [
    [10.0, 14.0, 18.0],
    [38.0, 28.0, 78.0],
    [122.0, 40.0, 98.0],
    [212.0, 84.0, 66.0],
    [244.0, 168.0, 92.0],
    [255.0, 244.0, 210.0],
];

struct Picture {
    image: ColorImage,
    rate: u32,
    seconds: f64,
    found: Found,
}

fn colour(level: f32) -> Color32 {
    let at = ((level - FLOOR) / (TOP - FLOOR)).clamp(0.0, 1.0) * (COLOURS.len() - 1) as f32;
    let i = (at as usize).min(COLOURS.len() - 2);
    let part = at - i as f32;
    let mix = |c: usize| (COLOURS[i][c] * (1.0 - part) + COLOURS[i + 1][c] * part).round() as u8;
    Color32::from_rgb(mix(0), mix(1), mix(2))
}

/// The power in each row of one column, from the lowest frequency up.
struct Columns {
    sums: Vec<f32>,
    counts: Vec<u32>,
}

fn look(sources: &Sources, track: &Track, stop: &AtomicBool) -> Option<Picture> {
    let mut source = Source::open(sources.open(&track.id).ok()?, 0.0).ok()?;
    let (mut block, mut window, mut at) = (Vec::new(), Vec::with_capacity(2 * WINDOW), 0u64);
    let (mut shape, mut meter, mut spectra) = (None, None, Spectra::new());
    let mut all = Columns {
        sums: vec![0.0; COLUMNS * ROWS],
        counts: vec![0; COLUMNS],
    };
    let per_row = WINDOW / 2 / ROWS;
    while let Ok(Some(format)) = source.next(&mut block) {
        if stop.load(Relaxed) {
            return None;
        }
        let channels = usize::from(format.channels.max(1));
        let now = (format.rate, channels);
        if *shape.get_or_insert(now) != now {
            break;
        }
        let meter = meter.get_or_insert_with(|| Meter::new(format.rate, format.channels));
        meter.add(&block);
        let total = (track.seconds * f64::from(format.rate)).max(1.0);
        let scale = 1.0 / (2_147_483_648.0 * channels as f32);
        for frame in block.chunks_exact(channels) {
            window.push(frame.iter().map(|s| *s as f32).sum::<f32>() * scale);
            if window.len() < WINDOW {
                continue;
            }
            let middle = (at + WINDOW as u64 / 2) as f64;
            let column = ((middle / total * COLUMNS as f64) as usize).min(COLUMNS - 1);
            let into = &mut all.sums[column * ROWS..][..ROWS];
            for (bin, power) in spectra.of(&window).enumerate() {
                into[bin / per_row] += power / per_row as f32;
            }
            all.counts[column] += 1;
            at += WINDOW as u64;
            window.clear();
        }
    }
    let (rate, _) = shape?;
    Some(Picture {
        image: paint(&all),
        rate,
        seconds: track.seconds,
        found: meter?.finish(),
    })
}

fn paint(all: &Columns) -> ColorImage {
    let mut pixels = vec![colour(FLOOR); COLUMNS * ROWS];
    let mut last = None;
    for x in 0..COLUMNS {
        // A short track has fewer windows than columns: each lasts until the next.
        if all.counts[x] > 0 {
            last = Some(x);
        }
        let Some(from) = last else { continue };
        let many = all.counts[from] as f32;
        for (row, sum) in all.sums[from * ROWS..][..ROWS].iter().enumerate() {
            pixels[(ROWS - 1 - row) * COLUMNS + x] = colour(origin::db(sum / many));
        }
    }
    ColorImage::new([COLUMNS, ROWS], pixels)
}

/// The spectrogram that is open.
pub struct Look {
    pub track: Arc<Track>,
    coming: Option<Receiver<Option<Picture>>>,
    picture: Option<(Picture, TextureHandle)>,
    stop: Arc<AtomicBool>,
}

impl Drop for Look {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Look {
    pub fn open(ctx: &Context, sources: Sources, track: Arc<Track>) -> Look {
        let (tx, coming) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (ctx, song, halt) = (ctx.clone(), track.clone(), stop.clone());
        std::thread::spawn(move || {
            // A file that makes a codec panic has no picture, and that is told.
            let picture = catch_unwind(AssertUnwindSafe(|| look(&sources, &song, &halt)));
            let _ = tx.send(picture.unwrap_or_default());
            ctx.request_repaint();
        });
        Look {
            track,
            coming: Some(coming),
            picture: None,
            stop,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.coming.is_none()
    }

    /// What the file seems to come from, once it was read.
    pub fn verdict(&self) -> Option<String> {
        let found = &self.picture.as_ref()?.0.found;
        Some(origin::describe(&self.track, found))
    }

    /// The picture with its axes, in `size`.
    pub fn show(&mut self, ui: &mut Ui, size: Vec2) {
        if let Some(coming) = &self.coming
            && let Ok(picture) = coming.try_recv()
        {
            self.coming = None;
            self.picture = picture.map(|mut p| {
                let image = std::mem::take(&mut p.image);
                let shown = ui
                    .ctx()
                    .load_texture("spectrum", image, TextureOptions::LINEAR);
                (p, shown)
            });
        }
        let (whole, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        let label = "Espectrograma: tempo da esquerda para a direita, graves embaixo";
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, label));
        let rect = Rect::from_min_max(whole.min + vec2(46.0, 6.0), whole.max - vec2(8.0, 22.0));
        let painter = ui.painter();
        let Some((picture, texture)) = &self.picture else {
            painter.rect_filled(rect, 4.0, colour(FLOOR));
            if self.coming.is_some() {
                let place = Rect::from_center_size(rect.center(), Vec2::splat(28.0));
                egui::Spinner::new()
                    .color(theme().accent)
                    .paint_at(ui, place);
            } else {
                let text = "Este arquivo não pôde ser lido";
                let ink = Color32::from_gray(220);
                painter.text(rect.center(), Align2::CENTER_CENTER, text, body(15.0), ink);
            }
            return;
        };
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture.id(), rect, uv, Color32::WHITE);
        let ink = theme().muted;
        let edge = picture.rate as f32 / 2000.0;
        let step = match edge {
            ..25.0 => 5.0,
            ..50.0 => 10.0,
            ..100.0 => 20.0,
            _ => 50.0,
        };
        let mut khz = 0.0;
        while khz < edge {
            let y = rect.bottom() - rect.height() * khz / edge;
            let at = pos2(rect.left() - 6.0, y.max(rect.top() + 6.0));
            let text = match khz {
                0.0 => "0 kHz".to_string(),
                _ => format!("{khz:.0}"),
            };
            painter.text(at, Align2::RIGHT_CENTER, text, body(11.5), ink);
            let line = egui::Stroke::new(1.0, Color32::from_white_alpha(24));
            painter.hline(rect.x_range(), y, line);
            khz += step;
        }
        for (part, align) in [
            (0.0, Align2::LEFT_TOP),
            (0.5, Align2::CENTER_TOP),
            (1.0, Align2::RIGHT_TOP),
        ] {
            let at = pos2(rect.left() + rect.width() * part, rect.bottom() + 5.0);
            let text = clock(picture.seconds * f64::from(part));
            painter.text(at, align, text, body(11.5), ink);
        }
        // What the pointer is on.
        if let Some(p) = response.hover_pos().filter(|p| rect.contains(*p)) {
            let hz = (rect.bottom() - p.y) / rect.height() * edge;
            let time = f64::from((p.x - rect.left()) / rect.width()) * picture.seconds;
            let text = format!("{} · {hz:.1} kHz", clock(time)).replace('.', ",");
            response.on_hover_text_at_pointer(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{temp, write_wav};
    use crate::source::{LocalFiles, TrackId};
    use std::f64::consts::TAU;

    #[test]
    fn a_tone_is_a_line_at_its_frequency() {
        let path = temp("tone.wav");
        let tone = |i: usize| (0.5 * (TAU * 11_025.0 * i as f64 / 44_100.0).sin() * 2e9) as i32;
        let samples: Vec<i32> = (0..44_100 * 4).flat_map(|i| [tone(i); 2]).collect();
        write_wav(&path, &samples, 44_100, 2, 16);
        let track = Track {
            id: TrackId::local(&path),
            seconds: 4.0,
            rate: 44_100,
            bits: Some(16),
            ..Track::default()
        };
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let picture = look(&sources, &track, &AtomicBool::new(false)).unwrap();
        let light = |x: usize, y: usize| {
            let c = picture.image.pixels()[y * COLUMNS + x];
            u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b())
        };
        for x in [20, 500, 990] {
            let brightest = (0..ROWS).max_by_key(|y| light(x, *y)).unwrap();
            assert!(brightest.abs_diff(ROWS / 2) <= 1, "{x}: {brightest}");
            assert!(light(x, 40) < 100);
        }
        assert!(look(&sources, &track, &AtomicBool::new(true)).is_none());
    }
}
