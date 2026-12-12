//! The DACs driven directly over USB. This stub knows none.

use crate::output::DeviceInfo;

/// The USB DACs plugged in that can be driven directly. Cheap, and empty without one.
pub fn list() -> Vec<DeviceInfo> {
    Vec::new()
}

/// Whether the user let the app use this DAC. Never blocks.
pub fn allowed(_: &str) -> bool {
    false
}

/// Shows Android's question. `changes()` grows when it is answered, and when a DAC comes or goes.
pub fn ask(_: &str) {}

pub fn changes() -> u64 {
    0
}

/// Rates the DAC offers, for the rate list; empty when not known yet.
pub fn rates(_: &str) -> Vec<u32> {
    Vec::new()
}
