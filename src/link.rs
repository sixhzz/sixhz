//! What the sixhz app for Android and the remote control of the PC say to each other. Both apps
//! are built from this file, so they cannot drift apart.
//!
//! The phone pairs as a browser does: it posts the 6-digit code to `/` and keeps the key the answer
//! gives. Every other request carries the key in the cookie. The library comes whole from
//! [`LIBRARY`], each track named by a token; [`FILE`] and the covers take only those tokens. The phone
//! also controls the player of the PC, as the page does, and moves the whole play queue from one to
//! the other through [`QUEUE`].

use crate::library::Track;
use crate::queue::Repeat;
use serde::{Deserialize, Serialize};

/// The first TCP port of the remote control, and the UDP port where PCs are found.
pub const PORT: u16 = 6600;
/// Sent by broadcast to [`PORT`] over UDP; each PC with the remote control on answers [`Here`].
pub const FINDER_ASK: &[u8] = b"sixhz?";
pub const COOKIE: &str = "sixhz";
pub const LIBRARY: &str = "/api/library";
/// Followed by a token: the file of that track as it is, in any byte range.
pub const FILE: &str = "/api/file/";
/// The header of such an answer when the track is only a part of the file, as a [`crate::source::Part`].
pub const PART: &str = "X-Sixhz-Part";
/// Followed by a token: the cover of that track's album, as JPEG.
pub const COVER: &str = "/cover/";

/// Followed by a token: the words of that track that the PC has, as `words::Words`, or null.
pub const WORDS: &str = "/api/words/";

/// What plays, as the page sees it. With `?v=<version>` it waits for something newer.
pub const STATE: &str = "/api/state";
/// Read, the play queue of the PC; posted, the one that takes its place. A [`Queue`] either way.
pub const QUEUE: &str = "/api/queue";

/// Posted by the phone with a [`crate::sync::Ask`]: the PC joins the lists of both and answers with
/// a [`crate::sync::Answer`].
pub const SYNC: &str = "/api/sync";
/// The longest [`SYNC`] request, in bytes.
pub const MAX_SYNC: usize = 16 * 1024 * 1024;

/// The answer of a PC to [`FINDER_ASK`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Here {
    /// The TCP port of the remote control.
    pub port: u16,
    pub name: String,
}

/// The play queue on its way between the PC and the phone, in playing order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub tracks: Vec<Queued>,
    /// Index in `tracks` of the one that plays, or waits paused.
    pub current: Option<usize>,
    /// Seconds into it.
    pub position: f64,
    pub playing: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queued {
    /// The token of the track; empty for one that is not in the library of the PC.
    pub id: String,
    /// Its place before shuffling.
    pub ord: u64,
    /// The number of the entry on the PC, to jump to it.
    #[serde(skip_serializing_if = "is_zero")]
    pub uid: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub artist: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The answer of [`LIBRARY`]. The id of each track is its token, 16 hex digits.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    /// The name of the PC.
    pub name: String,
    pub tracks: Vec<Track>,
}
