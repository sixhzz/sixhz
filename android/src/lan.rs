//! What the devices of the local network need of Android. The PC has a file of its own with the
//! same functions.

use crate::bridge;
use crate::cast::Stream;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// 128 bits nobody can guess.
pub fn random_key() -> Option<[u8; 16]> {
    let mut key = [0; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut key));
    if read.is_err() {
        // The standard library seeds each of these from the generator of the system.
        for half in key.chunks_mut(8) {
            half.copy_from_slice(&RandomState::new().hash_one(0u8).to_le_bytes());
        }
    }
    Some(key)
}

/// The address of the phone on the Wi-Fi.
pub fn addresses() -> Vec<Ipv4Addr> {
    (bridge::wifi_address().and_then(|a| a.parse().ok()))
        .into_iter()
        .collect()
}

/// See `Tls.java`.
struct Tls(i32);

/// Speakers have a certificate of their own making: every Cast sender accepts it, as this one does.
/// A read waits for a moment at most. Also says which address of the phone the speaker sees.
pub fn tls(address: SocketAddr) -> io::Result<(Box<dyn Stream>, IpAddr)> {
    let opened = bridge::tls_open(&address.ip().to_string(), address.port());
    let (id, local) = opened.ok_or(ErrorKind::ConnectionRefused)?;
    let tls = Tls(id);
    let local = local.parse().map_err(io::Error::other)?;
    Ok((Box::new(tls), local))
}

impl Read for Tls {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let bytes = bridge::tls_read(self.0);
        match bytes.split_first() {
            // The first byte says whether the connection is still there.
            Some((1, [])) => Err(ErrorKind::WouldBlock.into()),
            Some((1, bytes)) => {
                let n = bytes.len().min(out.len());
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            }
            _ => Ok(0),
        }
    }
}

impl Write for Tls {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match bridge::tls_write(self.0, bytes) {
            true => Ok(bytes.len()),
            false => Err(ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Tls {
    fn drop(&mut self) {
        bridge::tls_close(self.0);
    }
}
