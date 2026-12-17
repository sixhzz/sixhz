//! What the screens ask of Android, answered by the test.

use crate::client::PcFiles;
use crate::codec::{self, Codec};
use crate::outs::{self, Out};
use crate::player::Player;
use crate::queue::SavedQueue;
use crate::sleep::Sleep;
use crate::source::Sources;
use eframe::egui::Context;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Permission {
    Music,
    Notifications,
    Bluetooth,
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

pub fn choose_profile() {}

pub fn paste_profile() {}

pub fn take_profile() -> Option<Profile> {
    PROFILE.lock().unwrap().take()
}

pub fn on_shown(tell: impl Fn(bool) + Send + 'static) {
    tell(true);
}

pub fn home() {}

pub fn stop_at(_: Option<Instant>) {}

pub struct Kept {
    pub player: Arc<Player>,
    pub sources: Sources,
    pub pc_files: PcFiles,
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

pub fn keep(_: Arc<Player>, _: (Sources, PcFiles), _: PathBuf, _: SavedQueue, _: &Context) {}
