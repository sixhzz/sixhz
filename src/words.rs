//! The words of a track, without the page that shows them: reads LRC texts, the `.lrc` file beside
//! the track and its tags, and the answers of lrclib.net, which are kept so that each track is asked
//! about once. The PC and the phone are built from this file; each has its own way to ask.

use crate::library::Track;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType};
use lofty::id3::v2::{
    Frame, FrameFlags, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame, TimestampFormat,
};
use lofty::prelude::*;
use lofty::probe::Probe;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

pub const CACHE: &str = "lyrics-online.json";
/// Raised when what is kept changes, so that older answers are asked for again.
pub const CACHE_VERSION: u32 = 1;
pub const LRCLIB: &str = "https://lrclib.net/api/get";
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// Seconds from the start of the track.
    pub at: f64,
    /// Empty for a pause.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Words {
    Synced(Vec<Line>),
    Plain(String),
    Instrumental,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// A `.lrc` beside the track.
    File,
    Tags,
    /// On the PC, asked by the phone.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Pc,
    Online,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lyrics {
    pub words: Words,
    pub source: Source,
}

/// What a search for one track's lyrics came to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub lyrics: Option<Lyrics>,
    /// lrclib.net could not be reached, so there may be lyrics after all.
    pub failed: bool,
}

/// The lines of an LRC text, in time order. `None` when no line has a time.
pub fn parse_lrc(text: &str) -> Option<Vec<Line>> {
    let mut offset = 0.0;
    let mut lines = Vec::new();
    for row in text.lines() {
        let (times, words) = split_row(row.trim_start_matches('\u{feff}'), &mut offset);
        let words = drop_word_times(words);
        lines.extend(times.into_iter().map(|at| Line {
            at,
            text: words.clone(),
        }));
    }
    if lines.is_empty() {
        return None;
    }
    // A positive offset shows the words sooner.
    for line in &mut lines {
        line.at = (line.at - offset).max(0.0);
    }
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    Some(lines)
}

/// The times at the start of a row and the words after them. A row of tags gives no times, but
/// may set the offset.
fn split_row<'a>(row: &'a str, offset: &mut f64) -> (Vec<f64>, &'a str) {
    let mut times = Vec::new();
    let mut rest = row.trim();
    while let Some(inside) = rest.strip_prefix('[')
        && let Some((tag, after)) = inside.split_once(']')
    {
        if let Some(at) = timestamp(tag) {
            times.push(at);
        } else if times.is_empty() {
            if let Some(ms) = tag.trim().strip_prefix("offset:") {
                *offset = ms.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            }
            return (times, "");
        } else {
            break;
        }
        rest = after.trim_start();
    }
    (times, rest.trim())
}

/// "mm:ss", "mm:ss.xx" or "mm:ss.xxx" in seconds.
fn timestamp(tag: &str) -> Option<f64> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (minutes, rest) = tag.trim().split_once(':')?;
    let (seconds, fraction) = match rest.split_once(['.', ':']) {
        Some((s, f)) => (s, f),
        None => (rest, "0"),
    };
    if !digits(minutes) || !digits(seconds) || !digits(fraction) || fraction.len() > 3 {
        return None;
    }
    let fraction = fraction.parse::<f64>().ok()? / 10f64.powi(fraction.len() as i32);
    Some(minutes.parse::<f64>().ok()? * 60.0 + seconds.parse::<f64>().ok()? + fraction)
}

/// Enhanced LRC times each word as `<mm:ss.xx>`; only the lines are followed here.
fn drop_word_times(words: &str) -> String {
    let mut out = String::with_capacity(words.len());
    let mut rest = words;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        out.push_str(&rest[..start]);
        let inside = &rest[start + 1..start + end];
        if timestamp(inside).is_none() {
            out.push_str(&rest[start..=start + end]);
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Synced when the text has times, plain otherwise, nothing when it is empty.
pub fn words_of(text: &str) -> Option<Words> {
    if let Some(lines) = parse_lrc(text) {
        return Some(Words::Synced(lines));
    }
    let text = text.trim();
    (!text.is_empty()).then(|| Words::Plain(text.replace("\r\n", "\n")))
}

/// The line being sung at `seconds`, `None` before the first.
pub fn current_line(lines: &[Line], seconds: f64) -> Option<usize> {
    lines.partition_point(|l| l.at <= seconds).checked_sub(1)
}

/// The lyrics on this computer: a `.lrc` of the same name first, then the tags, synced first.
pub fn local(path: &Path) -> Option<Lyrics> {
    let beside = std::fs::read(path.with_extension("lrc")).ok();
    if let Some(words) = beside.and_then(|b| words_of(&decode(&b))) {
        return Some(Lyrics {
            words,
            source: Source::File,
        });
    }
    tagged(path).map(|words| Lyrics {
        words,
        source: Source::Tags,
    })
}

/// LRC files are mostly UTF-8, but older ones were saved in the system's code page.
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Some(wide) = bytes.strip_prefix(b"\xFF\xFE") {
        let units = wide
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c));
        return char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn tagged(path: &Path) -> Option<Words> {
    if let Some(lines) = sylt(path) {
        return Some(Words::Synced(lines));
    }
    let options = ParseOptions::new().read_cover_art(false);
    let file = Probe::open(path)
        .and_then(|p| p.options(options).read())
        .ok()?;
    let texts = (file.tags().iter())
        .flat_map(|t| [ItemKey::Lyrics, ItemKey::UnsyncLyrics].map(|k| t.get_string(k)))
        .flatten();
    let mut plain = None;
    for words in texts.filter_map(words_of) {
        match words {
            Words::Synced(_) => return Some(words),
            _ => plain = plain.or(Some(words)),
        }
    }
    plain
}

/// ID3v2 keeps synced lyrics in a frame of their own, which the common tag reading skips.
fn sylt(path: &Path) -> Option<Vec<Line>> {
    let options = ParseOptions::new()
        .read_cover_art(false)
        .read_properties(false);
    let mut file = std::fs::File::open(path).ok()?;
    match FileType::from_path(path)? {
        FileType::Mpeg => sylt_lines(
            lofty::mpeg::MpegFile::read_from(&mut file, options)
                .ok()?
                .id3v2()?,
        ),
        FileType::Wav => sylt_lines(
            lofty::iff::wav::WavFile::read_from(&mut file, options)
                .ok()?
                .id3v2()?,
        ),
        FileType::Aiff => sylt_lines(
            lofty::iff::aiff::AiffFile::read_from(&mut file, options)
                .ok()?
                .id3v2()?,
        ),
        _ => None,
    }
}

fn sylt_lines(tag: &Id3v2Tag) -> Option<Vec<Line>> {
    let frames = tag.into_iter().filter(|f| f.id_str() == "SYLT");
    let parsed = frames.filter_map(|f| match f {
        Frame::Binary(b) => SynchronizedTextFrame::parse(
            &b.data,
            lofty::config::ParsingMode::BestAttempt,
            FrameFlags::default(),
        )
        .ok(),
        _ => None,
    });
    let lyrics = parsed
        .filter(|s| s.timestamp_format == TimestampFormat::MS)
        .find(|s| s.content_type == SyncTextContentType::Lyrics && !s.content.is_empty())?;
    let mut lines: Vec<Line> = (lyrics.content.into_iter())
        .map(|(ms, text)| Line {
            at: f64::from(ms) / 1000.0,
            text: text.trim().to_string(),
        })
        .collect();
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    Some(lines)
}

/// lrclib.net could not be reached or gave an answer that makes no sense.
#[derive(Debug, PartialEq)]
pub struct Unreachable;

/// What lrclib.net is asked: it matches all four, the duration within a couple of seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub seconds: u64,
}

impl Query {
    /// `None` when the track has too little to be found by.
    pub fn of(track: &Track) -> Option<Query> {
        let (artist, title) = (track.artist.trim(), track.title.trim());
        if artist.is_empty() || artist == "Artista desconhecido" || title.is_empty() {
            return None;
        }
        Some(Query {
            artist: artist.to_string(),
            title: title.to_string(),
            album: track.album.trim().to_string(),
            seconds: track.seconds.max(0.0).round() as u64,
        })
    }

    pub fn key(&self) -> String {
        let key = format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.artist, self.title, self.album, self.seconds
        );
        key.to_lowercase()
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Answer {
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

/// Reads an answer of lrclib.net. `Ok(None)` means it has no lyrics for the track.
pub fn read_answer(status: u16, body: &str) -> Result<Option<Words>, Unreachable> {
    match status {
        404 => Ok(None),
        200 => {
            let answer: Answer = serde_json::from_str(body).map_err(|_| Unreachable)?;
            let synced = answer.synced_lyrics.as_deref().and_then(parse_lrc);
            let plain = answer.plain_lyrics.as_deref().and_then(words_of);
            Ok(match (synced, plain) {
                (Some(lines), _) => Some(Words::Synced(lines)),
                (None, Some(words)) => Some(words),
                _ if answer.instrumental => Some(Words::Instrumental),
                _ => None,
            })
        }
        _ => Err(Unreachable),
    }
}

/// The answers of lrclib.net, "no lyrics" included, so that no track is asked about twice.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    pub version: u32,
    pub answers: HashMap<String, Option<Words>>,
}

impl Cache {
    pub fn load(dir: &Path) -> Cache {
        let read = std::fs::read(dir.join(CACHE)).ok();
        let cache: Option<Cache> = read.and_then(|b| serde_json::from_slice(&b).ok());
        cache
            .filter(|c| c.version == CACHE_VERSION)
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        let saved = serde_json::to_vec(&Cache {
            version: CACHE_VERSION,
            answers: self.answers.clone(),
        })?;
        std::fs::create_dir_all(dir)?;
        crate::files::replace(&dir.join(CACHE), &saved)?;
        Ok(())
    }
}

pub type Shared = Arc<Mutex<Option<Cache>>>;

/// The kept answer for the track, or a new one from `ask`, which is then kept.
pub fn online(
    track: &Track,
    dir: &Path,
    cache: &Shared,
    ask: impl FnOnce(&Query) -> Result<Option<Words>, Unreachable>,
) -> Result<Option<Words>, Unreachable> {
    let Some(query) = Query::of(track) else {
        return Ok(None);
    };
    let key = query.key();
    let kept = |cache: &Shared| {
        let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = cache.get_or_insert_with(|| Cache::load(dir));
        cache.answers.get(&key).cloned()
    };
    if let Some(answer) = kept(cache) {
        return Ok(answer);
    }
    let answer = ask(&query)?;
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    let cache = cache.get_or_insert_with(|| Cache::load(dir));
    cache.answers.insert(key, answer.clone());
    if let Err(e) = cache.save(dir) {
        crate::log::write(&format!("could not keep the lyrics: {e}"));
    }
    Ok(answer)
}

/// Looks where here does first, then, if allowed, on lrclib.net.
pub fn find(
    track: &Track,
    here: impl FnOnce() -> Option<Lyrics>,
    allowed: bool,
    dir: &Path,
    cache: &Shared,
    ask: impl FnOnce(&Query) -> Result<Option<Words>, Unreachable>,
) -> Found {
    if let Some(lyrics) = here() {
        return Found {
            lyrics: Some(lyrics),
            failed: false,
        };
    }
    if !allowed {
        return Found::default();
    }
    match online(track, dir, cache, ask) {
        Ok(words) => Found {
            lyrics: words.map(|words| Lyrics {
                words,
                source: Source::Online,
            }),
            failed: false,
        },
        Err(Unreachable) => Found {
            lyrics: None,
            failed: true,
        },
    }
}
