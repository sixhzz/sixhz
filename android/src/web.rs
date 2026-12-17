//! Requests to the internet, over the TLS of Android. Only for what the listener turned on.

use crate::bridge;

pub const AGENT: &str = concat!(
    "sixhz/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/)"
);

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

pub fn query(address: &str, values: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = (values.iter())
        .map(|(name, value)| format!("{name}={}", escape(value)))
        .collect();
    format!("{address}?{}", pairs.join("&"))
}

/// The status and the answer. None when nothing answered. Blocks.
pub fn request(
    method: &str,
    address: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    seconds: i32,
) -> Option<(u16, Vec<u8>)> {
    let mut all = vec![("User-Agent", AGENT)];
    all.extend(headers);
    bridge::http(method, address, &all, body, seconds)
}

/// Posts a form. See [`request`].
pub fn post(address: &str, form: &str) -> Option<(u16, Vec<u8>)> {
    let kind = [("Content-Type", "application/x-www-form-urlencoded")];
    request("POST", address, &kind, Some(form.as_bytes()), 20)
}

/// The status and the answer. None when nothing answered. Blocks.
pub fn get(address: &str) -> Option<(u16, Vec<u8>)> {
    bridge::http("GET", address, &[("User-Agent", AGENT)], None, 15)
}
