//! The DACs of a test, instead of those that are plugged in.

use crate::output::DeviceInfo;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

static DACS: Mutex<Vec<DeviceInfo>> = Mutex::new(Vec::new());
static ALLOWED: AtomicBool = AtomicBool::new(false);
static CHANGES: AtomicU64 = AtomicU64::new(0);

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

/// The listener says yes at once.
pub fn ask(_: &str) {
    ALLOWED.store(true, SeqCst);
    CHANGES.fetch_add(1, SeqCst);
}

pub fn changes() -> u64 {
    CHANGES.load(SeqCst)
}

pub fn rates(_: &str) -> Vec<u32> {
    vec![44_100, 48_000, 96_000, 192_000, 384_000]
}
