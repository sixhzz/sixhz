//! "Letra": the words of the track playing, line by line in time when they are synced. They come
//! from a `.lrc` file beside the track, from its tags, or, when the listener allows it, from
//! lrclib.net, whose answers are kept so that each track is asked about once.

use crate::app::{Action, App, View};
use crate::library::Track;
use crate::source::TrackId;
use crate::theme::theme;
use crate::widgets::*;
use eframe::egui::{
    self, Color32, Context, Label, Rect, RichText, ScrollArea, Sense, Ui, pos2, vec2,
};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType};
use lofty::id3::v2::{
    Frame, FrameFlags, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame, TimestampFormat,
};
use lofty::prelude::*;
use lofty::probe::Probe;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A microphone, as in other players.
const MIC: &str = "\u{E720}";
const CACHE: &str = "lyrics-online.json";
/// Raised when what is kept changes, so that older answers are asked for again.
const CACHE_VERSION: u32 = 1;
/// How long the lines stay where the listener scrolled them before following the music again.
const HOLD: Duration = Duration::from_secs(3);
const LRCLIB: &str = "https://lrclib.net/api/get";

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
fn decode(bytes: &[u8]) -> String {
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

    fn key(&self) -> String {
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

fn ask_lrclib(query: &Query) -> Result<Option<Words>, Unreachable> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent(format!(
            "sixhz/{} (https://github.com/)",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .into();
    let mut response = agent
        .get(LRCLIB)
        .query("artist_name", &query.artist)
        .query("track_name", &query.title)
        .query("album_name", &query.album)
        .query("duration", query.seconds.to_string())
        .call()
        .map_err(|_| Unreachable)?;
    let status = response.status().as_u16();
    let body = (response.body_mut().with_config().limit(1 << 20))
        .read_to_string()
        .map_err(|_| Unreachable)?;
    read_answer(status, &body)
}

/// The answers of lrclib.net, "no lyrics" included, so that no track is asked about twice.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    version: u32,
    answers: HashMap<String, Option<Words>>,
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
        crate::store::replace(&dir.join(CACHE), &saved)?;
        Ok(())
    }
}

type Shared = Arc<Mutex<Option<Cache>>>;

/// The kept answer for the track, or a new one from `ask`, which is then kept.
fn online(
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

/// Looks on this computer first, then, if allowed, on lrclib.net.
fn find(
    track: &Track,
    allowed: bool,
    dir: &Path,
    cache: &Shared,
    ask: impl FnOnce(&Query) -> Result<Option<Words>, Unreachable>,
) -> Found {
    if let Some(lyrics) = track.id.path().and_then(local) {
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

/// What the page shows and where its lines are.
pub struct Panel {
    dir: PathBuf,
    cache: Shared,
    /// The track looked for, and whether lrclib.net could be asked then.
    key: Option<(TrackId, bool)>,
    found: Option<Found>,
    job: Option<Receiver<Found>>,
    /// How far down the lines are, `None` to jump without gliding.
    scroll: Option<f32>,
    /// When the listener last scrolled the lines.
    held: Option<Instant>,
    /// The line shown as being sung.
    line: Option<usize>,
}

impl Panel {
    pub fn new(dir: &Path) -> Panel {
        Panel {
            dir: dir.to_path_buf(),
            cache: Shared::default(),
            key: None,
            found: None,
            job: None,
            scroll: None,
            held: None,
            line: None,
        }
    }

    #[cfg(test)]
    pub fn found(&self) -> Option<&Found> {
        self.found.as_ref()
    }

    #[cfg(test)]
    pub fn line(&self) -> Option<usize> {
        self.line
    }

    /// Starts looking when the track or the setting changed, and takes in what was found.
    fn follow(&mut self, ctx: &Context, track: &Arc<Track>, allowed: bool) {
        let key = (track.id.clone(), allowed);
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.found = None;
            (self.scroll, self.held, self.line) = (None, None, None);
            let (tx, rx) = mpsc::channel();
            let (track, dir, cache, ctx) = (
                track.clone(),
                self.dir.clone(),
                self.cache.clone(),
                ctx.clone(),
            );
            std::thread::spawn(move || {
                // A file that makes the tag reader panic just has no lyrics.
                let work = || find(&track, allowed, &dir, &cache, ask_lrclib);
                let found = catch_unwind(AssertUnwindSafe(work)).unwrap_or_default();
                drop(tx.send(found));
                ctx.request_repaint();
            });
            self.job = Some(rx);
        }
        if let Some(job) = &self.job {
            match job.try_recv() {
                Ok(found) => self.found = Some(found),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.found = Some(Found::default()),
            }
            self.job = None;
        }
    }
}

/// The "Letra" button of the player bar, lit while the page is open.
pub fn button(app: &mut App, ui: &mut Ui, rect: Rect) {
    let open = app.view == View::Lyrics;
    let ink = if open { theme().accent } else { theme().muted };
    let response = ui.interact(rect, ui.scope_id().with("lyrics"), Sense::click());
    paint_icon_button(ui, rect, &response, MIC, 15.0, ink);
    let label = "Letra";
    if as_button(ui, response, label)
        .on_hover_text(label)
        .clicked()
    {
        app.actions.push(if open {
            Action::Back
        } else {
            Action::Go(View::Lyrics)
        });
    }
}

pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(12.0);
    let mut on = app.settings.online_lyrics;
    if ui
        .checkbox(&mut on, "Buscar letras na internet (LRCLIB)")
        .clicked()
    {
        app.actions.push(Action::SetOnlineLyrics(on));
    }
    let text =
        "Para faixas sem letra no computador, o título e o artista são enviados a lrclib.net.";
    ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let Some(entry) = app.player.current() else {
        return message(
            ui,
            "Nada tocando",
            "Toque uma música para ver a letra dela aqui.",
        );
    };
    let track = entry.track;
    app.lyrics
        .follow(ui.ctx(), &track, app.settings.online_lyrics);
    let found = app.lyrics.found.clone();
    header(ui, &track, found.as_ref());
    let Some(found) = found else {
        ui.add_space(24.0);
        ui.label(RichText::new("Procurando a letra…").color(theme().muted));
        return;
    };
    match found.lyrics.map(|l| l.words) {
        Some(Words::Synced(lines)) => synced(app, ui, &lines),
        Some(Words::Plain(text)) => plain(ui, &text),
        Some(Words::Instrumental) => message(ui, "Instrumental", "Esta faixa não tem letra."),
        None => missing(app, ui, found.failed),
    }
}

fn header(ui: &mut Ui, track: &Track, found: Option<&Found>) {
    ui.add_space(20.0);
    ui.add(Label::new(RichText::new(&track.title).font(serif(26.0))).truncate());
    let source = found
        .and_then(|f| f.lyrics.as_ref())
        .map(|l| match l.source {
            Source::File => "Letra do arquivo .lrc",
            Source::Tags => "Letra das etiquetas do arquivo",
            Source::Online => "Letra de lrclib.net",
        });
    let under = match source {
        Some(source) => format!("{} · {source}", track.artist),
        None => track.artist.clone(),
    };
    ui.add(Label::new(RichText::new(under).color(theme().muted)).truncate());
    ui.add_space(12.0);
}

/// What the page says when it has no lines to show.
fn message(ui: &mut Ui, title: &str, text: &str) {
    ui.add_space((ui.available_height() * 0.16).min(90.0));
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(MIC).font(glyph(34.0)).color(theme().muted));
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(serif(24.0)));
        ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    });
}

fn missing(app: &mut App, ui: &mut Ui, failed: bool) {
    if failed {
        message(
            ui,
            "Sem conexão",
            "Não foi possível buscar a letra em lrclib.net agora.",
        );
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            if secondary_button(ui, icon::REFRESH, "Tentar de novo").clicked() {
                app.lyrics.key = None;
            }
        });
        return;
    }
    if app.settings.online_lyrics {
        return message(
            ui,
            "Sem letra",
            "Nenhuma letra foi encontrada para esta faixa.",
        );
    }
    message(ui, "Sem letra", "Esta faixa não tem letra no computador.");
    ui.vertical_centered(|ui| {
        ui.add_space(12.0);
        if secondary_button(ui, icon::CLOUD, "Buscar letra na internet").clicked() {
            app.actions.push(Action::SetOnlineLyrics(true));
        }
        ui.add_space(6.0);
        let text = "O título e o artista da faixa são enviados a lrclib.net.";
        ui.add(Label::new(RichText::new(text).color(theme().muted).size(12.5)).wrap());
    });
}

fn plain(ui: &mut Ui, text: &str) {
    ui.label(RichText::new("Letra sem sincronia").color(theme().muted));
    ui.add_space(10.0);
    let size = type_size(ui.available_width()) * 0.8;
    ScrollArea::vertical()
        .id_salt("plain-lyrics")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_max_width(760.0);
            let words = RichText::new(text).font(bold(size)).color(theme().text);
            ui.add(Label::new(words).wrap());
            ui.add_space(40.0);
        });
}

/// Large in a large window, still readable in a small one.
fn type_size(width: f32) -> f32 {
    (width / 20.0).clamp(20.0, 30.0)
}

/// The lines, the one being sung lit and kept in the middle, each one a way to go there.
fn synced(app: &mut App, ui: &mut Ui, lines: &[Line]) {
    let area = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(area, Sense::hover());
    let width = area.width().min(760.0);
    let size = type_size(area.width());
    let gap = size * 0.6;
    let painter = ui.painter_at(area);
    let galleys: Vec<_> = (lines.iter())
        .map(|l| {
            let text = if l.text.is_empty() { "···" } else { &l.text };
            painter.layout(text.to_string(), bold(size), Color32::PLACEHOLDER, width)
        })
        .collect();
    let mut tops = Vec::with_capacity(lines.len());
    let mut y = 0.0;
    for g in &galleys {
        tops.push(y);
        y += g.size().y + gap;
    }
    let now = app.player.position();
    let current = current_line(lines, now);
    let focus = current.unwrap_or(0);
    let target = tops[focus] + galleys[focus].size().y / 2.0 - area.height() * 0.45;
    let scroll = glide(app, ui, &response, target, (-area.height() * 0.45, y));
    app.lyrics.line = current;

    for (i, (line, galley)) in lines.iter().zip(&galleys).enumerate() {
        let top = area.top() + tops[i] - scroll;
        let rect = Rect::from_min_size(pos2(area.left(), top), galley.size());
        if rect.bottom() < area.top() || rect.top() > area.bottom() {
            continue;
        }
        let mut ink = match current {
            Some(c) if c == i => theme().text,
            Some(c) if i < c => theme().muted.gamma_multiply(0.55),
            _ => theme().muted,
        };
        if !line.text.is_empty() {
            let place = rect.expand2(vec2(8.0, 4.0)).intersect(area);
            let hit = ui.interact(place, ui.scope_id().with(("lyric", i)), Sense::click());
            if hit.hovered() {
                painter.rect_filled(place, 6.0, theme().hover);
                ink = theme().text;
            }
            focus_ring(ui, &hit, place, 6.0);
            if as_button(ui, hit, &line.text).clicked() {
                app.player.seek(line.at);
                app.lyrics.held = None;
            }
        }
        painter.galley(rect.min, galley.clone(), ink);
    }
    // The next line needs a frame of its own when its time comes.
    if app.player.is_playing()
        && let Some(next) = lines.get(current.map_or(0, |c| c + 1))
    {
        let wait = (next.at - now).max(0.01);
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(wait));
    }
}

/// Moves the lines toward `target`, or where the wheel puts them for a while.
fn glide(app: &mut App, ui: &Ui, response: &egui::Response, target: f32, range: (f32, f32)) -> f32 {
    let panel = &mut app.lyrics;
    let mut scroll = panel.scroll.unwrap_or(target);
    let wheel = if response.hovered() {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    if wheel != 0.0 {
        scroll -= wheel;
        panel.held = Some(Instant::now());
    }
    match panel.held.map(|t| t.elapsed()) {
        Some(held) if held < HOLD => ui.ctx().request_repaint_after(HOLD - held),
        _ => {
            panel.held = None;
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            scroll += (target - scroll) * (1.0 - (-dt * 9.0).exp());
            if (target - scroll).abs() < 0.5 {
                scroll = target;
            } else {
                ui.ctx().request_repaint();
            }
        }
    }
    let scroll = scroll.clamp(range.0, range.1.max(range.0));
    panel.scroll = Some(scroll);
    scroll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{temp, write_wav};
    use lofty::config::WriteOptions;
    use lofty::tag::{Tag, TagType};

    fn line(at: f64, text: &str) -> Line {
        Line {
            at,
            text: text.into(),
        }
    }

    #[test]
    fn lrc_lines_come_in_time_order_with_tags_left_out() {
        let text = "\u{feff}[ar:Someone]\n[ti:Song]\n[length: 03:20]\n\
                    [00:01.50]First\r\n[00:03.250] Second \n\n[00:05]\nno time here\n[01:02.5]Late";
        let lines = parse_lrc(text).unwrap();
        assert_eq!(
            lines,
            [
                line(1.5, "First"),
                line(3.25, "Second"),
                line(5.0, ""),
                line(62.5, "Late")
            ]
        );
    }

    #[test]
    fn a_line_with_several_times_is_sung_each_time() {
        let lines = parse_lrc("[00:10.00][00:30.00]Chorus\n[00:20.00]Verse").unwrap();
        let texts: Vec<_> = lines.iter().map(|l| (l.at, l.text.as_str())).collect();
        assert_eq!(texts, [(10.0, "Chorus"), (20.0, "Verse"), (30.0, "Chorus")]);
    }

    #[test]
    fn the_offset_moves_every_line_and_never_before_the_start() {
        let lines = parse_lrc("[offset:+500]\n[00:00.20]A\n[00:02.00]B").unwrap();
        assert_eq!(lines, [line(0.0, "A"), line(1.5, "B")]);
        let lines = parse_lrc("[offset:-250]\n[00:01.00]A").unwrap();
        assert_eq!(lines, [line(1.25, "A")]);
    }

    #[test]
    fn word_times_of_enhanced_lrc_are_dropped() {
        let lines = parse_lrc("[00:01.00]<00:01.00>Hello <00:01.50>there <b>you</b>").unwrap();
        assert_eq!(lines, [line(1.0, "Hello there <b>you</b>")]);
    }

    #[test]
    fn text_without_times_is_plain_and_bad_times_do_not_count() {
        assert_eq!(parse_lrc("Just words\nand more"), None);
        assert_eq!(parse_lrc("[1:2:3.4]x\n[aa:bb]y\n[00:01.1234]z"), None);
        assert_eq!(
            words_of("  Just words\r\nand more \n"),
            Some(Words::Plain("Just words\nand more".into()))
        );
        assert_eq!(words_of(" \n "), None);
        // A bracket after the times belongs to the words.
        let lines = parse_lrc("[00:04.00][Chorus] la").unwrap();
        assert_eq!(lines, [line(4.0, "[Chorus] la")]);
    }

    #[test]
    fn the_current_line_is_the_last_one_started() {
        let lines = [
            line(1.0, "a"),
            line(2.0, "b"),
            line(2.0, "c"),
            line(5.0, "d"),
        ];
        assert_eq!(current_line(&lines, 0.5), None);
        assert_eq!(current_line(&lines, 1.0), Some(0));
        assert_eq!(current_line(&lines, 1.99), Some(0));
        assert_eq!(current_line(&lines, 2.0), Some(2));
        assert_eq!(current_line(&lines, 4.9), Some(2));
        assert_eq!(current_line(&lines, 500.0), Some(3));
        assert_eq!(current_line(&[], 3.0), None);
    }

    #[test]
    fn old_lrc_files_in_the_windows_code_page_still_read() {
        assert_eq!(decode(b"[00:01.00]Cora\xe7\xe3o"), "[00:01.00]Coração");
        assert_eq!(decode("\u{feff}Olá".as_bytes()), "Olá");
        assert_eq!(decode(b"\xFF\xFEO\0i\0"), "Oi");
    }

    fn wav(name: &str) -> PathBuf {
        let path = temp(name).join("song.wav");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_wav(&path, &[0; 2000], 44_100, 2, 16);
        path
    }

    fn tag_lyrics(path: &Path, text: &str) {
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::UnsyncLyrics, text.into());
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    fn tag_sylt(path: &Path, content: Vec<(u32, String)>) {
        use lofty::TextEncoding;
        use lofty::id3::v2::{BinaryFrame, FrameId};
        let sylt = SynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"por",
            TimestampFormat::MS,
            SyncTextContentType::Lyrics,
            None,
            content,
        );
        let bytes = sylt.as_bytes(WriteOptions::default()).unwrap();
        let mut tag = Id3v2Tag::new();
        let id = FrameId::new("SYLT").unwrap();
        tag.insert(Frame::Binary(BinaryFrame::new(id, bytes)));
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    #[test]
    fn a_lrc_file_beside_the_track_comes_before_the_tags() {
        let path = wav("lyrics-priority");
        assert_eq!(local(&path), None);
        tag_lyrics(&path, "Plain words");
        let found = local(&path).unwrap();
        assert_eq!(found.source, Source::Tags);
        assert_eq!(found.words, Words::Plain("Plain words".into()));
        std::fs::write(path.with_extension("lrc"), "[00:01.00]From the file").unwrap();
        let found = local(&path).unwrap();
        assert_eq!(found.source, Source::File);
        assert_eq!(found.words, Words::Synced(vec![line(1.0, "From the file")]));
    }

    #[test]
    fn lrc_text_in_the_tags_counts_as_synced() {
        let path = wav("lyrics-tag-lrc");
        tag_lyrics(&path, "[00:02.00]Timed\n[00:04.00]Words");
        let found = local(&path).unwrap();
        assert_eq!(
            found.words,
            Words::Synced(vec![line(2.0, "Timed"), line(4.0, "Words")])
        );
    }

    #[test]
    fn synced_lyrics_of_an_id3_frame_are_read() {
        let path = wav("lyrics-sylt");
        tag_sylt(&path, vec![(2500, "Dois".into()), (1000, " Um ".into())]);
        let found = local(&path).unwrap();
        assert_eq!(found.source, Source::Tags);
        assert_eq!(
            found.words,
            Words::Synced(vec![line(1.0, "Um"), line(2.5, "Dois")])
        );
    }

    #[test]
    fn answers_of_lrclib_are_read() {
        let synced = r#"{"id":1,"trackName":"A","artistName":"B","albumName":"C","duration":200,
            "instrumental":false,"plainLyrics":"One\nTwo","syncedLyrics":"[00:01.00] One\n[00:02.00] Two"}"#;
        assert_eq!(
            read_answer(200, synced),
            Ok(Some(Words::Synced(vec![
                line(1.0, "One"),
                line(2.0, "Two")
            ])))
        );
        let plain = r#"{"instrumental":false,"plainLyrics":"One\nTwo","syncedLyrics":null}"#;
        assert_eq!(
            read_answer(200, plain),
            Ok(Some(Words::Plain("One\nTwo".into())))
        );
        let instrumental = r#"{"instrumental":true,"plainLyrics":null,"syncedLyrics":null}"#;
        assert_eq!(
            read_answer(200, instrumental),
            Ok(Some(Words::Instrumental))
        );
        let missing =
            r#"{"code":404,"name":"TrackNotFound","message":"Failed to find specified track"}"#;
        assert_eq!(read_answer(404, missing), Ok(None));
        assert_eq!(read_answer(200, "<html>"), Err(Unreachable));
        assert_eq!(read_answer(500, "{}"), Err(Unreachable));
    }

    fn song(path: &str) -> Track {
        Track {
            id: TrackId::new(path),
            title: "Águas de Março".into(),
            artist: "Elis Regina".into(),
            album: "Elis & Tom".into(),
            seconds: 212.4,
            ..Default::default()
        }
    }

    #[test]
    fn answers_are_kept_on_disk_and_not_asked_for_again() {
        let dir = temp("lyrics-cache");
        let _ = std::fs::remove_dir_all(&dir);
        let track = song("C:/nowhere/song.flac");
        let asked = std::cell::Cell::new(0);
        let ask = |q: &Query| {
            asked.set(asked.get() + 1);
            assert_eq!(q.seconds, 212);
            Ok(Some(Words::Plain("Abre a janela".into())))
        };
        let cache = Shared::default();
        let found = find(&track, true, &dir, &cache, ask);
        assert_eq!(
            found.lyrics.unwrap().words,
            Words::Plain("Abre a janela".into())
        );
        // A new start reads the file and does not ask.
        let cache = Shared::default();
        let found = find(&track, true, &dir, &cache, ask);
        assert_eq!(found.lyrics.unwrap().source, Source::Online);
        assert_eq!(asked.get(), 1);
        // "Nothing" is kept too.
        let other = Track {
            title: "Outra".into(),
            ..song("C:/nowhere/other.flac")
        };
        let nothing = |_: &Query| {
            asked.set(asked.get() + 1);
            Ok(None)
        };
        assert_eq!(find(&other, true, &dir, &cache, nothing), Found::default());
        assert_eq!(
            find(&other, true, &dir, &Shared::default(), nothing),
            Found::default()
        );
        assert_eq!(asked.get(), 2);
        let saved = Cache::load(&dir);
        assert_eq!(saved.answers.len(), 2);
    }

    #[test]
    fn an_older_cache_and_a_failed_ask_are_not_kept() {
        let dir = temp("lyrics-cache-old");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = r#"{"version":0,"answers":{"x":null}}"#;
        std::fs::write(dir.join(CACHE), old).unwrap();
        assert_eq!(Cache::load(&dir), Cache::default());
        let track = song("C:/nowhere/song.flac");
        let failed = find(&track, true, &dir, &Shared::default(), |_| Err(Unreachable));
        assert!(failed.failed);
        assert!(Cache::load(&dir).answers.is_empty());
    }

    #[test]
    fn nothing_is_asked_when_it_is_not_allowed_or_the_track_is_unknown() {
        let dir = temp("lyrics-not-asked");
        let never = |_: &Query| -> Result<Option<Words>, Unreachable> { panic!("asked") };
        let track = song("C:/nowhere/song.flac");
        assert_eq!(
            find(&track, false, &dir, &Shared::default(), never),
            Found::default()
        );
        let unknown = Track {
            artist: "Artista desconhecido".into(),
            ..track
        };
        assert_eq!(
            find(&unknown, true, &dir, &Shared::default(), never),
            Found::default()
        );
        // Lyrics on the computer are enough.
        let path = wav("lyrics-local-first");
        tag_lyrics(&path, "Aqui");
        let here = song(&path.to_string_lossy());
        let found = find(&here, true, &dir, &Shared::default(), never);
        assert_eq!(found.lyrics.unwrap().source, Source::Tags);
    }
}
