//! Requests to the internet and to servers of the listener, only for what they turned on. The
//! phone has functions of the same names over the TLS of Android, in `android/src/web.rs`.

use std::sync::LazyLock;
use std::time::Duration;

pub const AGENT: &str = concat!(
    "sixhz/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/)"
);
const LARGEST: u64 = 64 << 20;

/// `text` as it goes in an address.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b.into());
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Put among the headers of a request with what only one server may see, and not sent: an answer
/// that points elsewhere is then not followed.
pub const STAY: (&str, &str) = ("Sixhz-Stay", "1");

static CLIENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .user_agent(AGENT)
        .build()
        .new_agent()
});

/// The status and the answer. None when nothing answered. Blocks, so never on the thread of the
/// window.
pub fn request(
    method: &str,
    address: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    seconds: i32,
) -> Option<(u16, Vec<u8>)> {
    let mut request = ureq::http::Request::builder().method(method).uri(address);
    let stays = headers.contains(&STAY);
    for (name, value) in headers.iter().filter(|h| **h != STAY) {
        request = request.header(*name, *value);
    }
    let request = request.body(body.unwrap_or_default()).ok()?;
    let request = CLIENT
        .configure_request(request)
        .timeout_global(Some(Duration::from_secs(seconds.max(1) as u64)))
        .allow_non_standard_methods(true)
        .max_redirects(if stays { 0 } else { 10 })
        .max_redirects_will_error(!stays)
        .build();
    let mut response = CLIENT.run(request).ok()?;
    let body = response
        .body_mut()
        .with_config()
        .limit(LARGEST)
        .read_to_vec()
        .ok()?;
    Some((response.status().as_u16(), body))
}

/// How long the file at `address` is. None when that is not said. Blocks.
pub fn size(address: &str, seconds: u64) -> Option<u64> {
    let response = CLIENT
        .get(address)
        .header("Range", "bytes=0-0")
        .config()
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build()
        .call()
        .ok()?;
    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    match response.status().as_u16() {
        206 => header("Content-Range")?.rsplit_once('/')?.1.parse().ok(),
        200 => header("Content-Length")?.parse().ok(),
        _ => None,
    }
}

/// Posts a form. See [`request`].
pub fn post(address: &str, form: &str) -> Option<(u16, Vec<u8>)> {
    let kind = [("Content-Type", "application/x-www-form-urlencoded")];
    request("POST", address, &kind, Some(form.as_bytes()), 20)
}
