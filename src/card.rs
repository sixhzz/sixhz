//! The card to share: a picture the size of a story, with the cover and the name of a song.

use crate::library::Track;
use crate::listens::{Period, Recap, minutes_heard, period_name, thousands};
use crate::widgets::{Face, count};
use ab_glyph::{Font, FontVec, Glyph, PxScale, ScaleFont};
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView, Pixel, Rgb, RgbImage};

pub const WIDTH: u32 = 1080;
pub const HEIGHT: u32 = 1920;
/// Apps cover the top and the bottom of a story with their own buttons: nothing is there.
const COVER: u32 = 820;
const COVER_TOP: u32 = 380;
const ROUND: f32 = 36.0;
const ROOM: f32 = 900.0;

const BACK: [u8; 3] = [0x13, 0x1b, 0x1e];
const INK: [u8; 3] = [0xee, 0xe9, 0xdd];
const MUTED: [u8; 3] = [0xc3, 0xc9, 0xc1];
const ACCENT: [u8; 3] = [0xf0, 0x8a, 0x5d];

/// A face, and the ones that have the letters it does not, read when they are first needed.
struct Letters {
    fonts: Vec<FontVec>,
    others: Vec<std::path::PathBuf>,
}

impl Letters {
    fn of(face: Face) -> Option<Letters> {
        let font = FontVec::try_from_vec(crate::widgets::font_file(face)?).ok()?;
        Some(Letters {
            fonts: vec![font],
            others: crate::widgets::other_fonts(),
        })
    }

    /// Which font has `c`, the first one when none does.
    fn which(&mut self, c: char) -> usize {
        loop {
            let has = |f: &FontVec| f.glyph_id(c).0 != 0;
            if let Some(i) = self.fonts.iter().position(has) {
                return i;
            }
            if self.others.is_empty() {
                return 0;
            }
            let bytes = std::fs::read(self.others.remove(0)).ok();
            let font = bytes.and_then(|b| FontVec::try_from_vec_and_index(b, 0).ok());
            self.fonts.extend(font);
        }
    }

    /// The glyphs of one line from x = 0, with the font of each, and how wide it is.
    fn line(&mut self, text: &str, size: f32) -> (Vec<(usize, Glyph)>, f32) {
        let mut x = 0.0;
        let mut before = None;
        let mut glyphs = Vec::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            let i = self.which(c);
            let font = self.fonts[i].as_scaled(PxScale::from(size));
            let id = font.glyph_id(c);
            if let Some((j, last)) = before
                && i == j
            {
                x += font.kern(last, id);
            }
            let at = ab_glyph::point(x, font.ascent());
            glyphs.push((i, id.with_scale_and_position(PxScale::from(size), at)));
            x += font.h_advance(id);
            before = Some((i, id));
        }
        (glyphs, x)
    }

    /// `text` in at most `most` lines as wide as `room`, the last one cut with "…" when it is
    /// longer.
    fn wrap(&mut self, text: &str, size: f32, most: usize, room: f32) -> Vec<String> {
        let mut lines: Vec<String> = vec![String::new()];
        for word in text.split_whitespace() {
            let last = lines.last_mut().expect("there is always one");
            let longer = match last.is_empty() {
                true => word.to_string(),
                false => format!("{last} {word}"),
            };
            if last.is_empty() || self.line(&longer, size).1 <= room {
                *last = longer;
            } else {
                lines.push(word.to_string());
            }
        }
        if lines.len() > most {
            let rest = lines.split_off(most - 1).join(" ");
            lines.push(rest);
        }
        for line in &mut lines {
            if self.line(line, size).1 <= room {
                continue;
            }
            while !line.is_empty() && self.line(&format!("{line}…"), size).1 > room {
                line.pop();
            }
            *line = format!("{}…", line.trim_end());
        }
        lines
    }

    /// Draws a line in the middle of the card, from `top` down. Returns where the next one goes.
    fn draw(&mut self, on: &mut RgbImage, text: &str, size: f32, top: f32, ink: [u8; 3]) -> f32 {
        let left = (WIDTH as f32 - self.line(text, size).1) / 2.0;
        self.put(on, text, size, (left, top), ink)
    }

    /// The same from `left` on.
    fn put(
        &mut self,
        on: &mut RgbImage,
        text: &str,
        size: f32,
        (left, top): (f32, f32),
        ink: [u8; 3],
    ) -> f32 {
        let (glyphs, _) = self.line(text, size);
        for (i, mut glyph) in glyphs {
            glyph.position.x += left;
            glyph.position.y += top;
            let Some(shape) = self.fonts[i].outline_glyph(glyph) else {
                continue;
            };
            let from = shape.px_bounds().min;
            shape.draw(|x, y, much| {
                let (x, y) = (from.x as i64 + i64::from(x), from.y as i64 + i64::from(y));
                if let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
                    && x < WIDTH
                    && y < HEIGHT
                {
                    mix(on.get_pixel_mut(x, y), ink, much.min(1.0));
                }
            });
        }
        top + size * 1.22
    }
}

fn mix(under: &mut Rgb<u8>, over: [u8; 3], much: f32) {
    for (a, b) in under.0.iter_mut().zip(over) {
        *a = (f32::from(*a) * (1.0 - much) + f32::from(b) * much).round() as u8;
    }
}

/// The cover over the whole card, out of focus and dark enough for the words.
fn backdrop(cover: &DynamicImage) -> RgbImage {
    let (w, h) = cover.dimensions();
    let slice = (f64::from(h) * f64::from(WIDTH) / f64::from(HEIGHT)) as u32;
    let wide = slice.clamp(1, w);
    let part = cover.crop_imm((w - wide) / 2, 0, wide, h.max(1));
    // So few pixels are a blur by themselves once they are stretched.
    let few = part.resize_exact(18, 32, FilterType::Triangle).to_rgb8();
    let few = imageops::blur(&few, 2.0);
    let mut all = imageops::resize(&few, WIDTH, HEIGHT, FilterType::CatmullRom);
    for pixel in all.pixels_mut() {
        mix(pixel, BACK, 0.62);
    }
    all
}

/// How much of the pixel at `x`, `y` is inside a square of `side` with round corners.
fn inside(x: u32, y: u32, side: u32) -> f32 {
    let far = |v: u32| {
        let v = v as f32 + 0.5;
        (ROUND - v).max(v - (side as f32 - ROUND)).max(0.0)
    };
    (ROUND + 0.5 - far(x).hypot(far(y))).clamp(0.0, 1.0)
}

/// Draws the cover, or a plain square, with its corner at `left`, `top`.
fn paste(card: &mut RgbImage, cover: Option<&DynamicImage>, side: u32, (left, top): (u32, u32)) {
    let square = match cover {
        Some(cover) => cover
            .resize_to_fill(side, side, FilterType::Lanczos3)
            .to_rgb8(),
        None => RgbImage::from_pixel(side, side, Rgb([0x24, 0x32, 0x37])),
    };
    for (x, y, pixel) in square.enumerate_pixels() {
        let under = card.get_pixel_mut(left + x, top + y);
        mix(under, pixel.to_rgb().0, inside(x, y, side));
    }
}

fn ground(cover: Option<&DynamicImage>) -> RgbImage {
    match cover {
        Some(cover) => backdrop(cover),
        None => RgbImage::from_pixel(WIDTH, HEIGHT, Rgb(BACK)),
    }
}

/// What the picture of the "Retrospectiva" says.
#[derive(Clone, Debug, Default)]
pub struct Told {
    pub period: String,
    minutes: (String, &'static str),
    /// The song heard the most, who it is by and how often it played.
    best: [String; 3],
    songs: Vec<String>,
    artists: Vec<String>,
    numbers: String,
}

impl Told {
    pub fn new(recap: &Recap, period: Period) -> Told {
        let minutes = minutes_heard(recap.seconds);
        let names = |tops: &[crate::listens::Top]| -> Vec<String> {
            tops.iter().take(5).map(|t| t.name.clone()).collect()
        };
        let best = recap.songs.first().map(|t| {
            let times = format!("Tocou {}", count(t.plays, "vez", "vezes"));
            [t.name.clone(), t.artist.clone(), times]
        });
        let numbers = [
            count(recap.song_count, "música", "músicas"),
            count(recap.artist_count, "artista", "artistas"),
            count(recap.days, "dia com música", "dias com música"),
        ];
        Told {
            period: period_name(period),
            minutes: (
                thousands(minutes),
                match minutes {
                    1 => "minuto de música",
                    _ => "minutos de música",
                },
            ),
            best: best.unwrap_or_default(),
            songs: names(&recap.songs),
            artists: names(&recap.artists),
            numbers: numbers.join(" · "),
        }
    }
}

/// The "Retrospectiva" in one picture, over the cover of the song heard the most.
pub fn recap(told: &Told, cover: Option<&[u8]>) -> Option<RgbImage> {
    let mut title = Letters::of(Face::Serif)?;
    let mut strong = Letters::of(Face::Strong)?;
    let mut plain = Letters::of(Face::Text)?;
    let cover = cover.and_then(|bytes| image::load_from_memory(bytes).ok());
    let mut card = ground(cover.as_ref());
    let (left, side) = (90.0, 360u32);
    plain.draw(&mut card, "Minha retrospectiva de", 42.0, 240.0, MUTED);
    title.draw(&mut card, &told.period, 64.0, 288.0, INK);
    title.draw(&mut card, &told.minutes.0, 190.0, 380.0, ACCENT);
    strong.draw(&mut card, told.minutes.1, 46.0, 590.0, INK);

    paste(&mut card, cover.as_ref(), side, (left as u32, 710));
    let beside = left + side as f32 + 44.0;
    let room = WIDTH as f32 - beside - left;
    let [name, artist, times] = &told.best;
    let mut y = strong.put(&mut card, "Mais ouvida", 34.0, (beside, 740.0), ACCENT) + 8.0;
    for line in title.wrap(name, 54.0, 3, room) {
        y = title.put(&mut card, &line, 54.0, (beside, y), INK);
    }
    y += 6.0;
    for (text, ink) in [(artist, MUTED), (times, INK)] {
        for line in plain.wrap(text, 36.0, 1, room) {
            y = plain.put(&mut card, &line, 36.0, (beside, y), ink);
        }
    }

    let column = (WIDTH as f32 - 2.0 * left - 50.0) / 2.0;
    for (at, name, all) in [
        (left, "Músicas", &told.songs),
        (left + column + 50.0, "Artistas", &told.artists),
    ] {
        strong.put(&mut card, name, 36.0, (at, 1130.0), ACCENT);
        for (i, text) in all.iter().enumerate() {
            let y = 1192.0 + i as f32 * 58.0;
            strong.put(&mut card, &(i + 1).to_string(), 34.0, (at, y), MUTED);
            for line in plain.wrap(text, 34.0, 1, column - 40.0) {
                plain.put(&mut card, &line, 34.0, (at + 40.0, y), INK);
            }
        }
    }
    for line in plain.wrap(&told.numbers, 34.0, 1, ROOM) {
        plain.draw(&mut card, &line, 34.0, 1510.0, MUTED);
    }
    strong.draw(&mut card, "sixhz", 36.0, 1580.0, ACCENT);
    Some(card)
}

/// The card for `track`. None without the fonts of the system.
pub fn draw(track: &Track, cover: Option<&[u8]>) -> Option<RgbImage> {
    let mut title = Letters::of(Face::Serif)?;
    let mut strong = Letters::of(Face::Strong)?;
    let mut plain = Letters::of(Face::Text)?;
    let cover = cover.and_then(|bytes| image::load_from_memory(bytes).ok());
    let mut card = ground(cover.as_ref());
    let left = (WIDTH - COVER) / 2;
    paste(&mut card, cover.as_ref(), COVER, (left, COVER_TOP));
    if cover.is_none()
        && let Some(first) = track.album.chars().chain(track.title.chars()).next()
    {
        let middle = (COVER_TOP + COVER / 2) as f32;
        title.draw(&mut card, &first.to_string(), 360.0, middle - 220.0, MUTED);
    }
    let mut y = (COVER_TOP + COVER) as f32 + 64.0;
    for line in title.wrap(&track.title, 68.0, 2, ROOM) {
        y = title.draw(&mut card, &line, 68.0, y, INK);
    }
    y += 12.0;
    for line in plain.wrap(&track.artist, 44.0, 1, ROOM) {
        plain.draw(&mut card, &line, 44.0, y, MUTED);
    }
    strong.draw(&mut card, "sixhz", 36.0, 1580.0, ACCENT);
    Some(card)
}

pub fn png(card: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    let _ = card.write_with_encoder(encoder);
    out
}

/// A cover as a JPEG of at most `side` pixels a side.
pub fn small(cover: &[u8], side: u32) -> Option<Vec<u8>> {
    let image = image::load_from_memory(cover).ok()?;
    let image = image.thumbnail(side, side).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&image)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recap_fits_in_one_picture() {
        let cover = RgbImage::from_fn(300, 300, |x, y| Rgb([(x / 2) as u8, 90, (y / 2) as u8]));
        let long = "Um nome bem comprido que não cabe na coluna de jeito nenhum";
        let told = Told {
            period: "dezembro de 2026".into(),
            minutes: ("123.456".into(), "minutos de música"),
            best: [long, "Elis Regina e muitos convidados", "Tocou 87 vezes"].map(String::from),
            songs: vec![long.into(); 5],
            artists: vec!["Elis Regina".into(); 5],
            numbers: "963 músicas · 212 artistas · 301 dias com música".into(),
        };
        let card = recap(&told, Some(&png(&cover))).unwrap();
        assert_eq!(card.dimensions(), (WIDTH, HEIGHT));
        let lit = |x, y| card.get_pixel(x, y).0.iter().all(|c| *c > 190);
        assert!((1130..1500).any(|y| (90..990).any(|x| lit(x, y))));
        let sides = || (0..80).chain(1000..1080);
        assert!(!(0..HEIGHT).any(|y| sides().any(|x| lit(x, y))));
        if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
            card.save(std::path::Path::new(&dir).join("recap.png"))
                .unwrap();
        }
        // Hardly anything heard, and no cover.
        let lib = crate::library::Library::new(Vec::new());
        let nothing = Recap::new(&[], Period::All, &chrono::Local, &lib);
        let little = Told::new(&nothing, Period::Year(2026));
        assert_eq!(little.period, "2026");
        assert_eq!(little.minutes.0, "1");
        assert!(recap(&little, None).is_some());
    }

    #[test]
    fn the_card_has_the_cover_and_the_names() {
        let cover = RgbImage::from_fn(300, 300, |x, _| {
            Rgb([if x < 150 { 200 } else { 40 }, 90, 60])
        });
        let track = Track {
            title:
                "Uma música de nome muito comprido que não cabe em duas linhas de jeito nenhum, \
                    nem com letras pequenas 日本"
                    .into(),
            artist: "Elis Regina".into(),
            ..Track::default()
        };
        let card = draw(&track, Some(&png(&cover))).unwrap();
        assert_eq!(card.dimensions(), (WIDTH, HEIGHT));
        let middle = COVER_TOP + COVER / 2;
        assert_eq!(card.get_pixel(200, middle).0, [200, 90, 60]);
        assert_eq!(card.get_pixel(880, middle).0, [40, 90, 60]);
        // The words are light on a dark ground, and never touch the sides.
        let lit = |x, y| card.get_pixel(x, y).0.iter().all(|c| *c > 190);
        let words = 1264..1600;
        assert!(words.clone().any(|y| (90..990).any(|x| lit(x, y))));
        assert!(
            !words
                .clone()
                .any(|y| (0..80).chain(1000..1080).any(|x| lit(x, y)))
        );
        if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
            card.save(std::path::Path::new(&dir).join("card.png"))
                .unwrap();
            let none = draw(&track, None).unwrap();
            none.save(std::path::Path::new(&dir).join("card-none.png"))
                .unwrap();
        }
        assert!(small(&png(&cover), 100).is_some_and(|s| s.starts_with(&[0xff, 0xd8])));
        assert!(draw(&Track::default(), Some(b"not a picture")).is_some());
    }
}
