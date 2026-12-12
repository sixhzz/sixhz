//! What the sixhz app for Android and the remote control of the PC say to each other. Both apps
//! are built from this file, so they cannot drift apart.
//!
//! The phone pairs as a browser does: it posts the 6-digit code to `/` and keeps the key the answer
//! gives. Every other request carries the key in the cookie. The library comes whole from
//! [`LIBRARY`], each track named by a token; [`FILE`] and the covers take only those tokens.

use crate::library::Track;
use serde::{Deserialize, Serialize};

/// The first TCP port of the remote control, and the UDP port where PCs are found.
pub const PORT: u16 = 6600;
/// Sent by broadcast to [`PORT`] over UDP; each PC with the remote control on answers [`Here`].
pub const FINDER_ASK: &[u8] = b"sixhz?";
pub const COOKIE: &str = "sixhz";
pub const LIBRARY: &str = "/api/library";
/// Followed by a token: the file of that track as it is, in any byte range.
pub const FILE: &str = "/api/file/";
/// Followed by a token: the cover of that track's album, as JPEG.
pub const COVER: &str = "/cover/";

/// The answer of a PC to [`FINDER_ASK`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Here {
    /// The TCP port of the remote control.
    pub port: u16,
    pub name: String,
}

/// The answer of [`LIBRARY`]. The id of each track is its token, 16 hex digits.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    /// The name of the PC.
    pub name: String,
    pub tracks: Vec<Track>,
}
