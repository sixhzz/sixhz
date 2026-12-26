//! What the screens ask of Android, answered by the test.

use crate::client::PcFiles;
use crate::codec::{self, Codec};
use crate::downloads::Downloads;
use crate::outs::{self, Out};
use crate::player::Player;
use crate::queue::SavedQueue;
use crate::servers::Servers;
use crate::sleep::Sleep;
use crate::source::Sources;
use eframe::egui::Context;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Permission {
    Music,
    Notifications,
    Bluetooth,
    Files,
}

pub struct Profile {
    pub name: String,
    pub text: Option<String>,
}

/// Whether the app may do what it asks for. Without it nothing is read from the disk.
pub static ALLOWED: AtomicBool = AtomicBool::new(false);
pub static ROUTED: AtomicI32 = AtomicI32::new(0);
/// The bars of the system, in pixels.
pub static INSETS: Mutex<[i32; 4]> = Mutex::new([0; 4]);
pub static FONT: Mutex<f32> = Mutex::new(1.0);
pub static PROFILE: Mutex<Option<Profile>> = Mutex::new(None);
static OUTPUTS: Mutex<String> = Mutex::new(String::new());
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// What `Codec.java` answers.
pub static CODEC: Mutex<&str> = Mutex::new("");
/// How many times Android was asked to link the app to the headphones.
pub static LINKED: AtomicU64 = AtomicU64::new(0);

/// What is left on the disk of the phone.
pub static FREE: AtomicU64 = AtomicU64::new(64_000_000_000);

pub fn free_space(_: &Path) -> Option<u64> {
    Some(FREE.load(SeqCst))
}

/// The outputs of Android from now on, as `Outputs.java` lists them.
pub fn plug(list: &str) {
    *OUTPUTS.lock().unwrap() = list.into();
    CHANGES.fetch_add(1, SeqCst);
}

pub fn has(_: Permission) -> bool {
    ALLOWED.load(SeqCst)
}

pub fn ask(_: Permission) {}

pub fn answers() -> u64 {
    0
}

pub fn sdk() -> i32 {
    35
}

pub fn keyboard(_: bool) {}

pub fn bars(_: bool) {}

pub fn insets() -> [i32; 4] {
    *INSETS.lock().unwrap()
}

pub fn font_scale() -> f32 {
    *FONT.lock().unwrap()
}

pub fn outputs() -> Vec<Out> {
    outs::read(&OUTPUTS.lock().unwrap())
}

pub fn output_changes() -> u64 {
    CHANGES.load(SeqCst)
}

pub fn mixer_rate() -> Option<u32> {
    Some(48_000)
}

pub fn routed() -> i32 {
    ROUTED.load(SeqCst)
}

pub fn hold_volume() {}

pub fn codec() -> Codec {
    codec::read(&CODEC.lock().unwrap())
}

pub fn link_codec() {
    LINKED.fetch_add(1, SeqCst);
}

/// The folders with music, for the tests that read some.
pub static MUSIC: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub fn music_folders() -> Vec<PathBuf> {
    MUSIC.lock().unwrap().clone()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Files {
    Write,
    Trash,
}

/// What the listener answers to Android, and what was asked.
pub static GRANT: AtomicBool = AtomicBool::new(true);
pub static ASKED: Mutex<Option<(Files, Vec<PathBuf>)>> = Mutex::new(None);
pub static PICTURE: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// Answers the requests to the internet.
pub type Web = fn(&str, &str) -> Option<(u16, Vec<u8>)>;
pub static WEB: Mutex<Option<Web>> = Mutex::new(None);

pub fn ask_files(what: Files, paths: &[PathBuf]) {
    *ASKED.lock().unwrap() = Some((what, paths.to_vec()));
}

/// What goes to the trash is gone once it is allowed.
pub fn take_grant(what: Files) -> Option<bool> {
    let (_, paths) = ASKED.lock().unwrap().take_if(|a| a.0 == what)?;
    let yes = GRANT.load(SeqCst);
    if yes && what == Files::Trash {
        for path in paths {
            let _ = std::fs::remove_file(path);
        }
    }
    Some(yes)
}

pub fn put_file(path: &Path, from: &Path) -> bool {
    std::fs::copy(from, path).is_ok()
}

pub static FILE: Mutex<Option<(String, Vec<u8>)>> = Mutex::new(None);

pub fn choose_file() {}

pub fn take_file() -> Option<(String, Vec<u8>)> {
    FILE.lock().unwrap().take()
}

pub fn choose_picture() {}

pub fn take_picture() -> Option<Vec<u8>> {
    PICTURE.lock().unwrap().take()
}

pub fn http(
    method: &str,
    address: &str,
    _: &[(&str, &str)],
    _: Option<&[u8]>,
    _: i32,
) -> Option<(u16, Vec<u8>)> {
    let web = *WEB.lock().unwrap();
    web.and_then(|web| web(method, address))
}

pub fn tls_open(_: &str, _: u16) -> Option<(i32, String)> {
    None
}

pub fn tls_read(_: i32) -> Vec<u8> {
    Vec::new()
}

pub fn tls_write(_: i32, _: &[u8]) -> bool {
    false
}

pub fn tls_close(_: i32) {}

/// There is no keeper here: the screens follow the speaker by themselves.
pub fn wake_keeper() {}

pub fn take_word() -> Option<String> {
    None
}

pub fn choose_profile() {}

pub fn paste_profile() {}

pub fn take_profile() -> Option<Profile> {
    PROFILE.lock().unwrap().take()
}

pub fn on_shown(tell: impl Fn(bool) + Send + 'static) {
    tell(true);
}

pub fn home() {}

/// The folder that Android gives the app, for the tests that copy music.
pub static OWN: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The orders of a widget or a car begin now.
pub fn begun() {}

pub fn own_folder() -> Option<PathBuf> {
    OWN.lock().unwrap().clone()
}

pub fn downloading(_: Option<(&str, usize, usize)>) {}

pub fn converting(_: Option<(&str, usize, usize)>) {}

pub fn repaint() {}

/// What was copied on the phone.
pub static COPIED: Mutex<Option<String>> = Mutex::new(None);
/// The pages opened in the browser, and the pictures shared.
pub static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub static SHARED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

pub fn clipboard() -> Option<String> {
    COPIED.lock().unwrap().clone()
}

pub fn wifi_address() -> Option<String> {
    Some("127.0.0.1".into())
}

pub fn open_url(address: &str) {
    OPENED.lock().unwrap().push(address.into());
}

pub fn share(png: &[u8]) {
    SHARED.lock().unwrap().push(png.to_vec());
}

pub fn stop_at(_: Option<Instant>) {}

pub struct Kept {
    pub player: Arc<Player>,
    pub sources: Sources,
    pub pc_files: PcFiles,
    pub servers: Servers,
    pub downloads: Arc<Downloads>,
    pub sleep: Sleep,
}

/// What the next screens take up, when a test says that the app was closed and opened again.
pub static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

pub fn kept(_: &Context) -> Option<Kept> {
    KEPT.lock().unwrap().take()
}

pub fn leave(_: Sleep) {}

pub fn take_stopped() -> bool {
    false
}

/// The secrets of the test, instead of the key store of Android.
static SECRETS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

pub fn secret(name: &str) -> Option<String> {
    let all = SECRETS.lock().unwrap();
    all.iter().find(|s| s.0 == name).map(|s| s.1.clone())
}

pub fn keep_secret(name: &str, text: &str) -> bool {
    forget_secret(name);
    SECRETS.lock().unwrap().push((name.into(), text.into()));
    true
}

pub fn forget_secret(name: &str) -> bool {
    SECRETS.lock().unwrap().retain(|s| s.0 != name);
    true
}

type Read = (Sources, PcFiles, Servers, Arc<Downloads>);

pub fn keep(_: Arc<Player>, _: Read, _: PathBuf, _: SavedQueue, _: &Context) {}
