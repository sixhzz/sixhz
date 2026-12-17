//! Loads album covers on worker threads and keeps the recent ones as textures.

use crate::source::{Sources, TrackId};
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::{DynamicImage, ImageReader, Limits};
use std::collections::HashMap;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SIZE: u32 = 360;
/// Half a megabyte each. More than a large window shows at once.
const KEEP: usize = 80;
const WORKERS: usize = 3;
/// How long until a cover that did not come from the network is asked for again.
const AGAIN: Duration = Duration::from_secs(60);

/// The number is the last frame that asked for the cover.
enum Slot {
    Loading(u64),
    /// With the time to try again, if that can help.
    Missing(Option<Instant>),
    Ready(TextureHandle, u64),
}

enum Loaded {
    Image(ColorImage),
    /// Nothing came.
    Nothing,
    /// Something came, but it is not an image that can be shown.
    Useless,
}

/// Also when reading it crashes: the thread must live on for the next covers.
fn load(sources: &Sources, id: &TrackId) -> Loaded {
    let load = || match sources.cover(id) {
        Some(bytes) => decode(&bytes).map_or(Loaded::Useless, Loaded::Image),
        None => Loaded::Nothing,
    };
    catch_unwind(AssertUnwindSafe(load)).unwrap_or(Loaded::Useless)
}

/// Covers to load. The last one is the next, because it was asked for most recently.
#[derive(Default)]
struct Wanted {
    list: Mutex<(Vec<TrackId>, bool)>,
    changed: Condvar,
}

impl Wanted {
    /// The list, and whether the app is closing.
    fn lock(&self) -> MutexGuard<'_, (Vec<TrackId>, bool)> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next(&self) -> Option<TrackId> {
        let mut list = self.lock();
        loop {
            if list.1 {
                return None;
            }
            if let Some(id) = list.0.pop() {
                return Some(id);
            }
            list = self.changed.wait(list).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub struct Covers {
    slots: HashMap<TrackId, Slot>,
    wanted: Arc<Wanted>,
    loaded: Receiver<(TrackId, Loaded)>,
    frame: u64,
}

impl Covers {
    pub fn new(ctx: &Context, sources: Sources) -> Covers {
        let wanted = Arc::new(Wanted::default());
        let (tx, loaded) = mpsc::channel();
        for _ in 0..WORKERS {
            let (ctx, sources) = (ctx.clone(), sources.clone());
            let (wanted, tx) = (wanted.clone(), tx.clone());
            std::thread::Builder::new()
                .name("covers".into())
                .spawn(move || {
                    while let Some(id) = wanted.next() {
                        let loaded = load(&sources, &id);
                        if tx.send((id, loaded)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                })
                .expect("start a cover thread");
        }
        Covers {
            slots: HashMap::new(),
            wanted,
            loaded,
            frame: 0,
        }
    }

    /// Call once per frame: uploads what finished loading and forgets what is no longer on screen.
    pub fn update(&mut self, ctx: &Context) {
        self.frame += 1;
        while let Ok((id, loaded)) = self.loaded.try_recv() {
            let slot = match loaded {
                Loaded::Image(i) => {
                    let name = id.as_str().to_string();
                    Slot::Ready(
                        ctx.load_texture(name, i, TextureOptions::LINEAR),
                        self.frame,
                    )
                }
                // Not a file: the network may have failed, and work again soon.
                Loaded::Nothing if id.file().is_none() => {
                    ctx.request_repaint_after(AGAIN);
                    Slot::Missing(Some(Instant::now() + AGAIN))
                }
                Loaded::Nothing | Loaded::Useless => Slot::Missing(None),
            };
            self.slots.insert(id, slot);
        }
        let recent = self.frame.saturating_sub(2);
        // Scrolled past before its turn came: the covers on screen now go first.
        let slots = &mut self.slots;
        self.wanted.lock().0.retain(|id| {
            let stale = matches!(slots.get(id), Some(Slot::Loading(asked)) if *asked < recent);
            if stale {
                slots.remove(id);
            }
            !stale
        });
        let mut ages: Vec<u64> = self
            .slots
            .values()
            .filter_map(|s| match s {
                Slot::Ready(_, used) => Some(*used),
                _ => None,
            })
            .collect();
        if ages.len() > KEEP {
            ages.sort_unstable();
            // Never drop what was on screen a moment ago, however many covers that is.
            let limit = ages[ages.len() - KEEP].min(recent);
            self.slots
                .retain(|_, s| !matches!(s, Slot::Ready(_, used) if *used < limit));
        }
    }

    /// Forgets everything, so changed files show their new covers.
    pub fn clear(&mut self) {
        self.wanted.lock().0.clear();
        self.slots.clear();
    }

    /// `key` is the first track of the album.
    pub fn get(&mut self, key: &TrackId) -> Option<TextureHandle> {
        match self.slots.get_mut(key) {
            Some(Slot::Ready(texture, used)) => {
                *used = self.frame;
                Some(texture.clone())
            }
            Some(Slot::Loading(asked)) => {
                *asked = self.frame;
                None
            }
            Some(Slot::Missing(again)) if again.is_none_or(|t| Instant::now() < t) => None,
            Some(Slot::Missing(_)) | None => {
                self.slots.insert(key.clone(), Slot::Loading(self.frame));
                self.wanted.lock().0.push(key.clone());
                self.wanted.changed.notify_one();
                None
            }
        }
    }
}

impl Drop for Covers {
    fn drop(&mut self) {
        self.wanted.lock().1 = true;
        self.wanted.changed.notify_all();
    }
}

/// A square from the middle, `SIZE` wide. Made smaller by averaging pixels, which costs a fraction
/// of a fine filter and looks the same at this size; only a small cover gets the fine one.
fn fill(image: DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    if side <= SIZE {
        return image.resize_to_fill(SIZE, SIZE, image::imageops::FilterType::CatmullRom);
    }
    let square = image.crop_imm((width - side) / 2, (height - side) / 2, side, side);
    square.thumbnail_exact(SIZE, SIZE)
}

fn decode(bytes: &[u8]) -> Option<ColorImage> {
    // A small file can unpack into gigabytes.
    let mut limits = Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let image = fill(reader.decode().ok()?).to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Media, MusicSource};

    /// Has no covers, and says so only when the gate opens.
    struct Slow(Arc<Mutex<()>>, Arc<Mutex<Vec<TrackId>>>);

    impl MusicSource for Slow {
        fn owns(&self, _: &TrackId) -> bool {
            true
        }

        fn open(&self, _: &TrackId) -> anyhow::Result<Media> {
            anyhow::bail!("no audio")
        }

        fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
            let _open = self.0.lock().unwrap();
            self.1.lock().unwrap().push(id.clone());
            None
        }
    }

    #[test]
    fn what_was_scrolled_past_is_not_loaded() {
        let (gate, read) = (Arc::new(Mutex::new(())), Arc::default());
        let ctx = Context::default();
        let slow = Slow(gate.clone(), Arc::clone(&read));
        let mut covers = Covers::new(&ctx, Sources::new(vec![Box::new(slow)]));
        let id = |i: usize| TrackId::new(format!("slow:{i}"));
        let closed = gate.lock().unwrap();
        covers.update(&ctx);
        for i in 0..50 {
            assert!(covers.get(&id(i)).is_none());
        }
        // Now only the last one is on screen, and then one more.
        for _ in 0..5 {
            covers.update(&ctx);
            covers.get(&id(49));
            covers.get(&id(50));
        }
        drop(closed);
        let start = Instant::now();
        while !matches!(covers.slots.get(&id(50)), Some(Slot::Missing(_)))
            || !matches!(covers.slots.get(&id(49)), Some(Slot::Missing(_)))
        {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
            covers.update(&ctx);
            covers.get(&id(49));
            covers.get(&id(50));
        }
        // At most one that each worker had already begun, and the two on screen.
        assert!(read.lock().unwrap().len() <= WORKERS + 2);
        // The rest can be asked for again.
        assert!((0..49).any(|i| !covers.slots.contains_key(&id(i))));
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    /// Has a cover only from the second time on, and crashes for some.
    struct Moody(Mutex<Vec<TrackId>>);

    impl MusicSource for Moody {
        fn owns(&self, _: &TrackId) -> bool {
            true
        }

        fn open(&self, _: &TrackId) -> anyhow::Result<Media> {
            anyhow::bail!("no audio")
        }

        fn cover(&self, id: &TrackId) -> Option<Vec<u8>> {
            assert!(!id.as_str().contains("crash"), "a crash on purpose");
            let mut asked = self.0.lock().unwrap();
            asked.push(id.clone());
            (asked.iter().filter(|i| *i == id).count() > 1).then(|| png(4, 4))
        }
    }

    fn wait(covers: &mut Covers, ctx: &Context, id: &TrackId) {
        let start = Instant::now();
        loop {
            covers.update(ctx);
            covers.get(id);
            if !matches!(covers.slots.get(id), Some(Slot::Loading(_))) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{id:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_cover_that_did_not_come_is_asked_for_again_and_a_crash_stops_nothing() {
        let ctx = Context::default();
        let moody = Sources::new(vec![Box::new(Moody(Mutex::default()))]);
        let mut covers = Covers::new(&ctx, moody);
        // One for each thread, and one more.
        for i in 0..=WORKERS {
            wait(&mut covers, &ctx, &TrackId::new(format!("crash:{i}")));
        }
        let (remote, file) = (TrackId::new("net:1"), TrackId::new("C:/m/a.flac"));
        for id in [&remote, &file] {
            wait(&mut covers, &ctx, id);
            assert!(covers.get(id).is_none());
        }
        assert!(matches!(covers.slots[&file], Slot::Missing(None)));
        let Slot::Missing(Some(again)) = covers.slots[&remote] else {
            panic!("it would stay missing");
        };
        let left = again.saturating_duration_since(Instant::now());
        assert!(left > AGAIN / 2 && left <= AGAIN);
        // A minute later.
        let now = Slot::Missing(Some(Instant::now()));
        covers.slots.insert(remote.clone(), now);
        wait(&mut covers, &ctx, &remote);
        assert!(covers.get(&remote).is_some());
    }

    #[test]
    fn an_image_that_needs_too_much_memory_is_refused() {
        assert!(decode(&png(600, 400)).is_some());
        assert!(decode(&png(12_001, 1)).is_none());
        // Within the size, but 144 MB.
        assert!(decode(&png(12_000, 12_000)).is_none());
    }

    #[test]
    fn a_cover_is_averaged_down_to_a_square_from_its_middle() {
        // Red on the left, blue on the right.
        let halves = image::RgbImage::from_fn(2000, 1600, |x, _| match x < 1000 {
            true => image::Rgb([200, 0, 0]),
            false => image::Rgb([0, 0, 200]),
        });
        // A small one is made larger.
        let small = fill(DynamicImage::ImageRgb8(image::RgbImage::new(300, 200)));
        assert_eq!((small.width(), small.height()), (SIZE, SIZE));

        let mut bytes = Vec::new();
        let png = image::codecs::png::PngEncoder::new(&mut bytes);
        halves.write_with_encoder(png).unwrap();
        let shown = decode(&bytes).unwrap();
        assert_eq!(shown.resolution(), [SIZE as usize; 2]);
        let at = |x: usize| shown.pixels()[x + 180 * SIZE as usize];
        assert_eq!((at(10).r(), at(10).b()), (200, 0));
        assert_eq!((at(350).r(), at(350).b()), (0, 200));
    }
}
