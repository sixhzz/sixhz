//! The DACs of a test, instead of those that are plugged in.

use crate::output::{DeviceInfo, USB};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

static DACS: Mutex<Vec<DeviceInfo>> = Mutex::new(Vec::new());
static ALLOWED: AtomicBool = AtomicBool::new(false);
static CHANGES: AtomicU64 = AtomicU64::new(0);
static VOLUME: Mutex<f32> = Mutex::new(0.2);
/// Empty until the DAC has played.
pub static RATES: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// How many times Android asked the listener.
pub static ASKED: AtomicU64 = AtomicU64::new(0);

/// What is plugged in from now on, and whether the listener let the app use it.
pub fn plug(dacs: Vec<DeviceInfo>, allowed: bool) {
    *DACS.lock().unwrap() = dacs;
    ALLOWED.store(allowed, SeqCst);
    CHANGES.fetch_add(1, SeqCst);
}

pub fn list() -> Vec<DeviceInfo> {
    DACS.lock().unwrap().clone()
}

pub fn allowed(_: &str) -> bool {
    ALLOWED.load(SeqCst)
}

pub fn ask(_: &str) {
    ASKED.fetch_add(1, SeqCst);
}

pub fn ask_for_chosen() -> bool {
    false
}

pub fn changes() -> u64 {
    CHANGES.load(SeqCst)
}

pub fn rates(_: &str) -> Vec<u32> {
    RATES.lock().unwrap().clone()
}

pub fn start(_: &Path) {}

/// The only DAC of a test is the chosen one.
pub fn steers() -> bool {
    ALLOWED.load(SeqCst) && list().iter().any(|d| d.id.starts_with(USB))
}

pub fn volume() -> f32 {
    *VOLUME.lock().unwrap()
}

pub fn set_volume(volume: f32) {
    let most = list()
        .first()
        .map_or(1.0, |d| crate::limits::of(&crate::outs::Chosen::dac(&d.id)));
    *VOLUME.lock().unwrap() = volume.min(most);
}

pub fn take_note() -> Option<String> {
    None
}
