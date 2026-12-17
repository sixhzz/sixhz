//! Passwords and sessions, closed with a key that the key store of Android makes and never gives.
//! The PC has functions of the same names over the vault of Windows, in `src/vault.rs`.

use crate::bridge;
use anyhow::{Result, ensure};

pub fn load(name: &str) -> Option<String> {
    bridge::secret(name)
}

pub fn save(name: &str, text: &str) -> Result<()> {
    ensure!(
        bridge::keep_secret(name, text),
        "o cofre do Android não respondeu"
    );
    Ok(())
}

pub fn clear(name: &str) -> Result<()> {
    ensure!(
        bridge::forget_secret(name),
        "o cofre do Android não respondeu"
    );
    Ok(())
}
