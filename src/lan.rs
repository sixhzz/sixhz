//! What the devices of the local network need of Windows. The phone has a file of its own with the
//! same functions.

use crate::cast::{POLL, Stream};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

pub(crate) use crate::remote::random_key;

/// The addresses of this PC on local networks: devices are looked for on each of them.
pub fn addresses() -> Vec<Ipv4Addr> {
    // Tests ask nobody else.
    if cfg!(test) {
        return vec![Ipv4Addr::LOCALHOST];
    }
    (crate::remote::adapters().into_iter())
        .map(|c| c.address)
        .filter(|a| a.is_private() || a.is_link_local())
        .collect()
}

/// Speakers have a certificate of their own making: every Cast sender accepts it, as this one does.
/// A read waits for [`POLL`] at most. Also says which address of this PC the speaker sees.
pub fn tls(address: SocketAddr) -> io::Result<(Box<dyn Stream>, IpAddr)> {
    let tcp = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_nodelay(true)?;
    let local = tcp.local_addr()?.ip();
    let connector = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(io::Error::other)?;
    let tls = (connector.connect(&address.ip().to_string(), tcp))
        .map_err(|e| io::Error::other(e.to_string()))?;
    tls.get_ref().set_read_timeout(Some(POLL))?;
    Ok((Box::new(tls), local))
}
