//! Albums kept as one file: the list of tracks in a CUE sheet, beside the file or inside a FLAC.

use crate::library::{Track, fold};
use crate::source::{Part, TrackId};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Default, Debug, PartialEq)]
pub struct Sheet {
    title: String,
    performer: String,
    genre: String,
    year: Option<u32>,
    disc: Option<u32>,
    files: Vec<Group>,
}

/// A file of a sheet and its tracks.
#[derive(Default, Debug, PartialEq)]
struct Group {
    name: String,
    songs: Vec<Song>,
}

#[derive(Clone, Default, Debug, PartialEq)]
struct Song {
    number: u32,
    title: String,
    performer: String,
    /// In frames of a CD.
    start: u32,
}

/// The first word of a line and the rest, or what is in quotes first.
fn word(line: &str) -> (&str, &str) {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"') {
        let end = rest.find('"').unwrap_or(rest.len());
        return (&rest[..end], rest[end..].trim_start_matches('"').trim());
    }
    let end = line.find(char::is_whitespace).unwrap_or(line.len());
    (&line[..end], line[end..].trim())
}

/// "mm:ss:ff", where minutes go over 99 in long files.
fn frames(time: &str) -> Option<u32> {
    let mut parts = time.split(':').map(|p| p.trim().parse::<u32>().ok());
    let (m, s, f) = (parts.next()??, parts.next()??, parts.next()??);
    (s < 60 && f < 75).then(|| m.checked_mul(4500)?.checked_add(s * 75 + f))?
}

pub fn parse(text: &str) -> Sheet {
    let mut sheet = Sheet::default();
    // The track being read, until it is known where it begins.
    let mut song: Option<Song> = None;
    let mut placed = false;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let (name, rest) = word(line);
        let value = || word(rest).0.trim().to_string();
        match name.to_ascii_uppercase().as_str() {
            "FILE" => sheet.files.push(Group {
                name: value(),
                songs: Vec::new(),
            }),
            "TRACK" => {
                let (number, kind) = word(rest);
                placed = false;
                song = kind.eq_ignore_ascii_case("AUDIO").then(|| Song {
                    number: number.parse().unwrap_or(0),
                    ..Song::default()
                });
            }
            "TITLE" | "PERFORMER" => {
                let title = name.eq_ignore_ascii_case("TITLE");
                let to = match &mut song {
                    Some(s) if title => &mut s.title,
                    Some(s) => &mut s.performer,
                    None if title => &mut sheet.title,
                    None => &mut sheet.performer,
                };
                *to = value();
            }
            "INDEX" => {
                let (index, time) = word(rest);
                if let (Ok(1), Some(start), Some(s), false) =
                    (index.parse::<u32>(), frames(time), &mut song, placed)
                    && let Some(file) = sheet.files.last_mut()
                {
                    placed = true;
                    s.start = start;
                    file.songs.push(s.clone());
                }
            }
            "REM" => {
                let (what, rest) = word(rest);
                let value = word(rest).0.trim();
                match what.to_ascii_uppercase().as_str() {
                    "GENRE" => sheet.genre = value.into(),
                    "DATE" => sheet.year = value.get(..4).and_then(|y| y.parse().ok()),
                    "DISCNUMBER" => sheet.disc = value.parse().ok(),
                    _ => {}
                }
            }
            _ => {}
        }
        // The title and the artist come after the place in some sheets.
        if placed
            && let (Some(s), Some(file)) = (&song, sheet.files.last_mut())
            && let Some(last) = file.songs.last_mut()
        {
            last.clone_from(s);
        }
    }
    sheet
}

/// The tracks of one file of a sheet. `base` is the file read as one track. Empty when the sheet
/// does not cut it.
fn cut(sheet: &Sheet, group: &Group, base: &Track) -> Vec<Track> {
    let Some(file) = base.id.path() else {
        return Vec::new();
    };
    let whole = (base.seconds * 75.0) as u32;
    let mut songs: Vec<&Song> = group.songs.iter().filter(|s| s.start < whole).collect();
    songs.sort_by_key(|s| s.start);
    songs.dedup_by_key(|s| s.start);
    if songs.len() < 2 {
        return Vec::new();
    }
    let or = |first: &str, other: &str| match first {
        "" => other.to_string(),
        _ => first.to_string(),
    };
    let unknown = |name: &str| name == "Artista desconhecido";
    let ends = songs.iter().skip(1).map(|s| Some(s.start)).chain([None]);
    let cut = songs.iter().zip(ends).map(|(song, end)| {
        let length = match end {
            Some(end) => f64::from(end - song.start) / 75.0,
            None => base.seconds - f64::from(song.start) / 75.0,
        };
        let share = length / base.seconds;
        let artist = or(&song.performer, &sheet.performer);
        let artist = or(&artist, &base.artist);
        let album_artist = match &*base.album_artist {
            name if unknown(name) => &artist,
            name => name,
        };
        let part = Part {
            number: song.number,
            start: song.start,
            end,
        };
        Track {
            id: TrackId::part_of(file, part),
            title: match &*song.title {
                "" => format!("Faixa {:02}", song.number),
                title => title.to_string(),
            },
            album: or(&or(&sheet.title, &base.album), &base.title),
            album_artist: or(&sheet.performer, album_artist),
            artist,
            genre: or(&sheet.genre, &base.genre),
            year: sheet.year.or(base.year),
            disc: sheet.disc.unwrap_or(base.disc),
            number: song.number,
            seconds: length,
            size: (base.size as f64 * share) as u64,
            ..base.clone()
        }
    });
    cut.collect()
}

/// The sheet inside a FLAC file, where some programs keep it.
fn inside(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut name = [0; 4];
    file.read_exact(&mut name).ok()?;
    if &name != b"fLaC" {
        return None;
    }
    loop {
        let mut head = [0; 4];
        file.read_exact(&mut head).ok()?;
        let size = u32::from_be_bytes([0, head[1], head[2], head[3]]);
        if head[0] & 0x7f == 4 {
            let mut block = vec![0; size as usize];
            file.read_exact(&mut block).ok()?;
            return comment(&block, "CUESHEET");
        }
        if head[0] & 0x80 != 0 {
            return None;
        }
        file.seek(SeekFrom::Current(size.into())).ok()?;
    }
}

fn comment(mut block: &[u8], name: &str) -> Option<String> {
    let mut field = || {
        let (size, rest) = block.split_at_checked(4)?;
        let size = u32::from_le_bytes(size.try_into().ok()?) as usize;
        let (field, rest) = rest.split_at_checked(size)?;
        block = rest;
        Some(field)
    };
    field()?;
    block = block.get(4..)?;
    loop {
        let (size, rest) = block.split_at_checked(4)?;
        let size = u32::from_le_bytes(size.try_into().ok()?) as usize;
        let (field, rest) = rest.split_at_checked(size)?;
        block = rest;
        let text = String::from_utf8_lossy(field);
        if let Some((key, value)) = text.split_once('=')
            && key.eq_ignore_ascii_case(name)
        {
            return Some(value.to_string());
        }
    }
}

/// The tracks of a FLAC file that has its sheet inside.
pub fn cut_by_itself(base: &Track) -> Vec<Track> {
    let Some(path) = base.id.path().filter(|_| base.codec == "FLAC") else {
        return Vec::new();
    };
    let Some(sheet) = inside(path).map(|text| parse(&text)) else {
        return Vec::new();
    };
    (sheet.files.first()).map_or(Vec::new(), |group| cut(&sheet, group, base))
}

/// What a sheet beside music files makes of them: each file it cuts, with its tracks. `base` reads
/// a file as one track.
pub fn cut_beside(
    path: &Path,
    here: &[PathBuf],
    base: impl Fn(&Path) -> Option<Track>,
) -> Vec<(PathBuf, Vec<Track>)> {
    // A sheet is text of a few lines; anything larger is something else.
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|f| f.take(1 << 20).read_to_end(&mut bytes));
    if read.is_err() {
        return Vec::new();
    }
    let sheet = parse(&crate::words::decode(&bytes));
    let mut all = Vec::new();
    for group in sheet.files.iter().filter(|g| g.songs.len() > 1) {
        // Sheets often name the WAV that the file was made from.
        let name = group.name.rsplit(['/', '\\']).next().unwrap_or_default();
        let stem = |p: &Path| fold(&p.file_stem().unwrap_or_default().to_string_lossy());
        let exact = |p: &&PathBuf| {
            p.file_name()
                .is_some_and(|n| fold(&n.to_string_lossy()) == fold(name))
        };
        let file = (here.iter().find(exact))
            .or_else(|| here.iter().find(|p| stem(p) == stem(Path::new(name))))
            .or_else(|| here.iter().find(|p| stem(p) == stem(path)));
        if let Some(file) = file
            && let Some(base) = base(file)
        {
            let tracks = cut(&sheet, group, &base);
            if !tracks.is_empty() {
                all.push((file.clone(), tracks));
            }
        }
    }
    all
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const SHEET: &str = "REM GENRE Jazz\r\nREM DATE 1987\r\nPERFORMER \"Ana\"\r\n\
        TITLE \"Noite \"\r\nFILE \"Noite.wav\" WAVE\r\n  TRACK 01 AUDIO\r\n    TITLE \"Um\"\r\n\
        \x20   INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    TITLE \"Dois\"\r\n\
        \x20   PERFORMER \"Rui\"\r\n    INDEX 00 00:00:70\r\n    INDEX 01 00:01:10\r\n\
        \x20 TRACK 03 AUDIO\r\n    INDEX 01 00:02:00\r\n";

    #[test]
    fn a_sheet_cuts_the_file_where_each_track_begins() {
        let sheet = parse(SHEET);
        let base = Track {
            id: TrackId::local(Path::new("C:/m/Noite.flac")),
            seconds: 3.5,
            size: 3500,
            artist: "Artista desconhecido".into(),
            album_artist: "Artista desconhecido".into(),
            ..Track::default()
        };
        let tracks = cut(&sheet, &sheet.files[0], &base);
        let said: Vec<_> = (tracks.iter())
            .map(|t| (t.number, &*t.title, &*t.artist, t.id.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                (1, "Um", "Ana", "C:/m/Noite.flac|1:0-85"),
                (2, "Dois", "Rui", "C:/m/Noite.flac|2:85-150"),
                (3, "Faixa 03", "Ana", "C:/m/Noite.flac|3:150-"),
            ]
        );
        assert_eq!(tracks[2].seconds, 1.5);
        let first = &tracks[0];
        assert_eq!((&*first.album, &*first.album_artist), ("Noite", "Ana"));
        assert_eq!((&*first.genre, first.year), ("Jazz", Some(1987)));
        assert!(first.id.path().is_none(), "nothing may touch the file");
        assert_eq!(first.id.file(), Some(Path::new("C:/m/Noite.flac")));
    }

    #[test]
    fn odd_sheets_are_read_as_far_as_they_go() {
        assert_eq!(parse("not a sheet"), Sheet::default());
        // One file for each track: they have their own tags.
        let many = "FILE a.wav WAVE\nTRACK 01 AUDIO\nINDEX 01 0:0:0\n\
                    FILE b.wav WAVE\nTRACK 02 AUDIO\nINDEX 01 0:0:0";
        assert!(parse(many).files.iter().all(|f| f.songs.len() == 1));
        // A track of data, and a time that makes no sense.
        let data = "FILE a WAVE\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n\
                    TRACK 02 AUDIO\nINDEX 01 00:99:00\nINDEX 01 02:00:00\nTITLE \"x\"";
        let songs = &parse(data).files[0].songs;
        assert_eq!((songs.len(), songs[0].start), (1, 9000));
        assert_eq!(songs[0].title, "x");
        let mut block = 3u32.to_le_bytes().to_vec();
        block.extend(b"lib\x01\0\0\0\x0c\0\0\0cuesheet=abc");
        assert_eq!(comment(&block, "CUESHEET").as_deref(), Some("abc"));
        assert_eq!(comment(&block[..18], "CUESHEET"), None);
    }
}
