//! Music opened from outside the library: from Explorer, or dropped on the window.
//!
//! Only one copy of the app runs, and Explorer may start one per file. So every copy leaves its
//! paths in a folder and wakes the one that runs, which takes what came together as one request.

use crate::library::{self, Library, Track};
use crate::widgets::{serif, theme};
use eframe::egui::{self, Align2, Area, Context, RichText, vec2};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
};

/// Paths that arrive with less than this between them are one request.
const TOGETHER_MS: u32 = 300;
/// What nobody took after this long was meant for a copy that closed.
const STALE: Duration = Duration::from_secs(60);

/// The paths on the command line. They are relative to this process, not to the one that plays them.
pub fn arguments(args: impl Iterator<Item = OsString>) -> Vec<PathBuf> {
    args.filter_map(|a| std::path::absolute(a).ok()).collect()
}

/// Leaves paths for the copy that is running or about to run.
pub fn leave(data: &Path, paths: &[PathBuf]) -> anyhow::Result<()> {
    static LEFT: AtomicU32 = AtomicU32::new(0);
    let spool = spool(data);
    std::fs::create_dir_all(&spool)?;
    let name = format!("{}-{}", std::process::id(), LEFT.fetch_add(1, Relaxed));
    let temp = spool.join(format!("{name}.new"));
    std::fs::write(&temp, serde_json::to_vec(paths)?)?;
    // The other copy must never see half a file.
    std::fs::rename(&temp, spool.join(format!("{name}.json")))?;
    Ok(())
}

/// Tells the copy that is running to look at what was left.
pub fn wake(data: &Path) {
    if let Some(event) = Event::of(data) {
        event.set();
    }
}

fn spool(data: &Path) -> PathBuf {
    data.join("open")
}

/// Takes everything that was left. Old or damaged files are only deleted.
fn collect(spool: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(spool).into_iter().flatten().flatten() {
        let path = entry.path();
        let modified = entry.metadata().and_then(|m| m.modified());
        let stale = modified.is_ok_and(|m| m.elapsed().is_ok_and(|age| age > STALE));
        let ready = path.extension().is_some_and(|e| e == "json");
        // Another copy is still writing it.
        if !ready && !stale {
            continue;
        }
        if !stale && let Ok(bytes) = std::fs::read(&path) {
            let left: Vec<PathBuf> = serde_json::from_slice(&bytes).unwrap_or_default();
            paths.extend(left);
        }
        let _ = std::fs::remove_file(&path);
    }
    paths
}

/// A Windows event that all copies using the same data folder share.
struct Event(OwnedHandle);

impl Event {
    fn of(data: &Path) -> Option<Event> {
        // The name cannot hold a path, and test data must not wake the real app.
        let folder = md5::compute(data.to_string_lossy().to_lowercase());
        let name: Vec<u16> = format!("Local\\sixhz-open-{folder:x}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: the name ends in zero and outlives the call. The handle is checked, and nothing
        // else owns it.
        unsafe {
            let handle = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
            (!handle.is_null()).then(|| Event(OwnedHandle::from_raw_handle(handle)))
        }
    }

    fn set(&self) {
        // SAFETY: the handle is open as long as `self`.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }

    /// Whether it was set within that time. Sleeps until then.
    fn wait(&self, milliseconds: u32) -> bool {
        // SAFETY: the handle is open as long as `self`.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), milliseconds) == WAIT_OBJECT_0 }
    }
}

/// Receives what other copies leave.
struct Inbox {
    requests: Receiver<Vec<PathBuf>>,
    event: Arc<Event>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Inbox {
    fn new(ctx: &Context, data: &Path) -> Option<Inbox> {
        let event = Arc::new(Event::of(data)?);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, requests) = mpsc::channel();
        let (spool, ctx) = (spool(data), ctx.clone());
        let (event2, stop2) = (event.clone(), stop.clone());
        let thread = std::thread::spawn(move || watch(&spool, &event2, &stop2, &tx, &ctx));
        Some(Inbox {
            requests,
            event,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.event.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(
    spool: &Path,
    event: &Event,
    stop: &AtomicBool,
    requests: &Sender<Vec<PathBuf>>,
    ctx: &Context,
) {
    // The first round takes what was left before the event existed, this copy's own paths included.
    loop {
        while event.wait(TOGETHER_MS) && !stop.load(Relaxed) {}
        if stop.load(Relaxed) {
            return;
        }
        let paths = collect(spool);
        if !paths.is_empty() {
            let _ = requests.send(paths);
            ctx.request_repaint();
        }
        if !event.wait(INFINITE) {
            return;
        }
    }
}

#[derive(Default)]
pub struct Found {
    pub tracks: Vec<Arc<Track>>,
    pub unreadable: usize,
}

pub enum News {
    /// Still at it after a second, as with a large folder.
    Reading,
    Found(Found),
}

/// Turns paths into tracks, without holding up the interface.
pub struct Opener {
    ctx: Context,
    inbox: Option<Inbox>,
    reading: Option<(Receiver<Found>, Instant)>,
}

impl Opener {
    pub fn new(ctx: &Context, data: &Path) -> Opener {
        Opener {
            ctx: ctx.clone(),
            inbox: Inbox::new(ctx, data),
            reading: None,
        }
    }

    /// Reads what was dropped or left by another copy. The last request wins.
    pub fn update(&mut self, lib: &Arc<Library>, dropped: Vec<PathBuf>) -> Option<News> {
        let left = self
            .inbox
            .as_ref()
            .and_then(|i| i.requests.try_iter().last());
        if let Some(paths) = left.or(Some(dropped)).filter(|p| !p.is_empty()) {
            let (tx, rx) = mpsc::channel();
            let (lib, ctx) = (lib.clone(), self.ctx.clone());
            self.reading = Some((rx, Instant::now()));
            std::thread::spawn(move || {
                library::allow_large_covers();
                let _ = tx.send(find(&paths, &lib));
                ctx.request_repaint();
            });
        }
        let (rx, since) = self.reading.as_ref()?;
        let found = match rx.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(250));
                let slow = since.elapsed() > Duration::from_secs(1);
                return slow.then_some(News::Reading);
            }
            // A file so broken that its reader gave up.
            Err(TryRecvError::Disconnected) => Found::default(),
        };
        self.reading = None;
        Some(News::Found(found))
    }
}

fn is_music(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_lowercase();
        library::EXTENSIONS.contains(&e.as_str())
    })
}

/// The tracks in these files and folders, in the order of their albums: Explorer gives the paths in
/// an order that depends on where the mouse was.
fn find(paths: &[PathBuf], lib: &Library) -> Found {
    let key = |path: &Path| path.to_string_lossy().to_lowercase();
    // Windows ignores case in paths, the library does not.
    let mut known: HashMap<String, Arc<Track>> = (lib.files().into_iter())
        .filter_map(|t| Some((key(t.id.path()?), t)))
        .collect();
    let mut found = Found::default();
    let mut seen = std::collections::HashSet::new();
    for entry in (paths.iter()).flat_map(|p| walkdir::WalkDir::new(p).into_iter().flatten()) {
        let path = entry.path();
        if !entry.file_type().is_file() || !is_music(path) || !seen.insert(key(path)) {
            continue;
        }
        match known
            .remove(&key(path))
            .or_else(|| library::guarded(|| library::read(path)).ok().map(Arc::new))
        {
            Some(track) => found.tracks.push(track),
            None => found.unreadable += 1,
        }
    }
    found.tracks.sort_by(|a, b| order(a).cmp(&order(b)));
    found
}

fn order(t: &Track) -> (Option<&Path>, &str, u32, u32, &str) {
    let folder = t.id.path().and_then(Path::parent);
    (folder, &t.album, t.disc, t.number, t.id.as_str())
}

/// Covers the window while files are dragged over it.
pub fn overlay(ctx: &Context) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let screen = ctx.content_rect();
    Area::new(egui::Id::unique("drop"))
        .order(egui::Order::Tooltip)
        .fixed_pos(screen.min)
        .interactable(false)
        .show(ctx, |ui| {
            let frame = screen.shrink(16.0);
            let edge = egui::Stroke::new(2.0, theme().accent);
            ui.painter()
                .rect_filled(screen, 0.0, theme().bg.gamma_multiply(0.92));
            ui.painter()
                .rect_stroke(frame, 12.0, edge, egui::StrokeKind::Inside);
            let text = RichText::new("Solte para tocar").font(serif(34.0));
            let size = vec2(screen.width(), 48.0);
            let place = Align2::CENTER_CENTER.align_size_within_rect(size, screen);
            ui.place(place, egui::Label::new(text.color(theme().text)));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::temp;
    use std::fs;

    fn data(name: &str) -> PathBuf {
        let dir = temp(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// Asks like the app does, until something comes.
    fn next(inbox: &Inbox) -> Vec<PathBuf> {
        let wait = Duration::from_secs(10);
        let mut paths = inbox.requests.recv_timeout(wait).expect("a request");
        paths.sort();
        paths
    }

    #[test]
    fn copies_that_start_together_make_one_request() {
        let dir = data("open-together");
        let name = |i| PathBuf::from(format!("C:\\Música\\{i} Coração é 音楽.flac"));
        // The first copy leaves its own path before it listens.
        leave(&dir, &[name(0)]).unwrap();
        let inbox = Inbox::new(&Context::default(), &dir).unwrap();
        std::thread::scope(|s| {
            for writer in 0..2 {
                let dir = &dir;
                s.spawn(move || {
                    for i in 0..5 {
                        leave(dir, &[name(1 + writer * 5 + i)]).unwrap();
                        wake(dir);
                    }
                });
            }
        });
        let mut all: Vec<PathBuf> = (0..11).map(name).collect();
        all.sort();
        assert_eq!(next(&inbox), all);

        // A later one is a request of its own, and nothing comes twice.
        leave(&dir, &[name(99)]).unwrap();
        wake(&dir);
        assert_eq!(next(&inbox), [name(99)]);
        assert!(fs::read_dir(spool(&dir)).unwrap().next().is_none());
    }

    #[test]
    fn old_and_broken_files_are_not_opened() {
        let dir = data("open-stale");
        let path = PathBuf::from("C:\\m\\a.flac");
        leave(&dir, std::slice::from_ref(&path)).unwrap();
        let folder = spool(&dir);
        let age = |name: &str, seconds| {
            let file = fs::File::options().write(true).open(folder.join(name));
            let then = std::time::SystemTime::now() - Duration::from_secs(seconds);
            file.unwrap().set_modified(then).unwrap();
        };
        fs::write(folder.join("old.json"), r#"["C:\\m\\old.flac"]"#).unwrap();
        age("old.json", 3600);
        fs::write(folder.join("broken.json"), b"[\"C:\\\\m").unwrap();
        fs::write(folder.join("crashed.new"), b"[").unwrap();
        age("crashed.new", 3600);
        fs::write(folder.join("writing.new"), b"[").unwrap();
        assert_eq!(collect(&folder), [path]);
        // Only what is still being written stays.
        let left: Vec<_> = (fs::read_dir(&folder).unwrap())
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["writing.new"]);
        // No folder, no request.
        assert!(collect(&dir.join("missing")).is_empty());
    }

    #[test]
    fn known_files_use_the_library_and_the_rest_is_read() {
        let dir = data("open-find");
        let album = dir.join("Álbum");
        fs::create_dir_all(&album).unwrap();
        for (file, bytes) in [
            ("b.wav", &wav()[..]),
            ("broken.flac", b"no"),
            ("a.txt", b""),
        ] {
            fs::write(album.join(file), bytes).unwrap();
        }
        let known = |file: &str, number| {
            fs::write(album.join(file), b"never read").unwrap();
            Track {
                id: crate::source::TrackId::local(&album.join(file)),
                title: format!("Faixa {number}"),
                disc: 1,
                number,
                ..Default::default()
            }
        };
        let lib = Library::new(vec![known("z.flac", 1), known("y.flac", 2)]);

        // In the order of the album, although the second was given first, in another case.
        let shouted = PathBuf::from(album.join("y.flac").to_string_lossy().to_uppercase());
        let found = find(&[shouted.clone(), album.join("z.flac")], &lib);
        let titles: Vec<&str> = found.tracks.iter().map(|t| &*t.title).collect();
        assert_eq!((titles, found.unreadable), (vec!["Faixa 1", "Faixa 2"], 0));
        assert!(Arc::ptr_eq(
            &found.tracks[0],
            lib.track(&found.tracks[0].id).unwrap()
        ));

        // A folder and a file that is in it: each track once.
        let found = find(&[dir.clone(), shouted], &lib);
        let titles: Vec<&str> = found.tracks.iter().map(|t| &*t.title).collect();
        assert_eq!(titles, ["b", "Faixa 1", "Faixa 2"]);
        assert_eq!(found.unreadable, 1);

        let nothing = find(&[album.join("a.txt"), album.join("gone.flac")], &lib);
        assert!(nothing.tracks.is_empty() && nothing.unreadable == 0);
    }

    #[test]
    fn a_file_with_a_huge_cover_opens() {
        let dir = data("open-huge-cover");
        let path = dir.join("Álbum").join("a.wav");
        crate::library::tests::with_huge_cover(&path);
        let mut opener = Opener::new(&Context::default(), &dir.join("data"));
        let lib = Arc::new(Library::new(Vec::new()));
        let mut dropped = vec![path];
        let start = Instant::now();
        let found = loop {
            if let Some(News::Found(found)) = opener.update(&lib, std::mem::take(&mut dropped)) {
                break found;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        };
        let titles: Vec<&str> = found.tracks.iter().map(|t| &*t.title).collect();
        assert_eq!((titles, found.unreadable), (vec!["Com capa"], 0));
    }

    /// A tenth of a second of silence.
    fn wav() -> Vec<u8> {
        let data = [0u8; 8820];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(44_100u32.to_le_bytes());
        wav.extend(88_200u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        wav
    }

    #[test]
    fn relative_arguments_are_made_whole() {
        let here = std::env::current_dir().unwrap();
        let args = ["a b.flac", "C:/m/Ação.mp3", ""].map(OsString::from);
        assert_eq!(
            arguments(args.into_iter()),
            [here.join("a b.flac"), PathBuf::from("C:\\m\\Ação.mp3")]
        );
    }
}
