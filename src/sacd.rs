//! The image of a SACD, an ISO file: what it has inside and its sound, which is DSD in frames of
//! one 75th of a second spread over the sectors, most of the time compressed (see `dst.rs`).

use crate::dst::{Frames, Plain};
use crate::library::Track;
use crate::source::{Part, TrackId};
use anyhow::{Result, anyhow, bail};
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::io::MediaSource;

const SECTOR: usize = 2048;
const RATE: u32 = 2_822_400;
/// Where the table of contents of the disc is.
const CONTENTS: u64 = 510;
const AUDIO: u8 = 2;

type Sector = [u8; SECTOR];

/// The sectors of an image, which some programs write with what is around each.
struct Image<S> {
    stream: S,
    size: u64,
    before: u64,
}

impl<S: Read + Seek> Image<S> {
    /// `None` when it is no SACD.
    fn open(mut stream: S) -> io::Result<Option<Image<S>>> {
        for (size, before) in [(2048, 0), (2064, 12)] {
            let mut name = [0; 8];
            stream.seek(SeekFrom::Start(CONTENTS * size + before))?;
            match stream.read_exact(&mut name) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => continue,
                done => done?,
            }
            if &name == b"SACDMTOC" {
                return Ok(Some(Image {
                    stream,
                    size,
                    before,
                }));
            }
        }
        Ok(None)
    }

    fn read(&mut self, n: u64) -> io::Result<Box<Sector>> {
        let mut sector = Box::new([0; SECTOR]);
        let place = n.checked_mul(self.size).map(|p| p + self.before);
        let place = place.ok_or(io::ErrorKind::InvalidInput)?;
        self.stream.seek(SeekFrom::Start(place))?;
        self.stream.read_exact(&mut *sector)?;
        Ok(sector)
    }
}

/// Whether a stream is the image of a SACD. It is left at its start.
pub fn is_disc(stream: &mut dyn MediaSource) -> io::Result<bool> {
    let found = Image::open(&mut *stream)?.is_some();
    stream.rewind()?;
    Ok(found)
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Minutes, seconds and frames.
fn time(b: &[u8]) -> u64 {
    (u64::from(b[0]) * 60 + u64::from(b[1])) * 75 + u64::from(b[2])
}

/// The text at `at`, until a zero. Most discs use Latin letters; the others come out as they can.
fn text(sector: &Sector, at: usize) -> Option<String> {
    let rest = sector.get(at..).filter(|_| at > 0)?;
    let end = rest.iter().position(|b| *b == 0)?;
    let text = crate::words::decode(&rest[..end]);
    let text: String = (text.chars())
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The part of the disc with two channels, or with more when it has only that.
struct Area {
    channels: u16,
    packed: bool,
    first: u64,
    last: u64,
    tracks: Vec<Song>,
}

#[derive(Default)]
struct Song {
    title: Option<String>,
    artist: Option<String>,
    /// In frames.
    start: u64,
    length: u64,
}

impl Area {
    fn read<S: Read + Seek>(image: &mut Image<S>) -> Result<Area> {
        let contents = image.read(CONTENTS)?;
        let areas = [(64, 84), (72, 86)].map(|(at, size)| {
            let size = u64::from(be16(&*contents, size));
            (u64::from(be32(&*contents, at)), size)
        });
        let mut error = anyhow!("a imagem de SACD não tem som");
        for (start, size) in areas.into_iter().filter(|a| a.0 > 0) {
            match Area::at(image, start, size) {
                Ok(area) => return Ok(area),
                Err(e) => error = e,
            }
        }
        Err(error)
    }

    fn at<S: Read + Seek>(image: &mut Image<S>, start: u64, size: u64) -> Result<Area> {
        let head = image.read(start)?;
        if !matches!(&head[..8], b"TWOCHTOC" | b"MULCHTOC") {
            bail!("a imagem de SACD está danificada");
        }
        let channels = u16::from(head[32]);
        if !(1..=6).contains(&channels) || head[20] != 4 {
            bail!("a imagem de SACD tem um formato desconhecido");
        }
        let packed = match head[21] & 15 {
            0 => true,
            2 | 3 => false,
            _ => bail!("a imagem de SACD tem um formato desconhecido"),
        };
        let mut tracks: Vec<Song> = Vec::new();
        tracks.resize_with(head[69].into(), Song::default);
        let mut named = false;
        for n in 1..size.min(128) {
            let sector = image.read(start + n)?;
            match &sector[..8] {
                b"SACDTTxt" if !named => {
                    named = true;
                    for (i, track) in tracks.iter_mut().enumerate() {
                        names(&sector, be16(&*sector, 8 + 2 * i).into(), track);
                    }
                }
                b"SACDTRL2" => {
                    for (i, track) in tracks.iter_mut().enumerate() {
                        track.start = time(&sector[8 + 4 * i..]);
                        track.length = time(&sector[1028 + 4 * i..]);
                    }
                }
                _ => {}
            }
        }
        let area = Area {
            channels,
            packed,
            first: be32(&*head, 72).into(),
            last: be32(&*head, 76).into(),
            tracks,
        };
        if area.first == 0 || area.last < area.first {
            bail!("a imagem de SACD está danificada");
        }
        Ok(area)
    }
}

/// The title and the artist of a track, out of the list of texts at `at`.
fn names(sector: &Sector, at: usize, track: &mut Song) {
    let Some(&many) = sector.get(at).filter(|_| at > 0) else {
        return;
    };
    let mut at = at + 4;
    for _ in 0..many {
        let Some(&kind) = sector.get(at) else { return };
        let words = text(sector, at + 2);
        match kind {
            1 => track.title = words,
            2 => track.artist = words,
            _ => {}
        }
        // After its zero, and others that fill up.
        at += 2;
        while sector.get(at).is_some_and(|b| *b != 0) {
            at += 1;
        }
        while sector.get(at) == Some(&0) {
            at += 1;
        }
    }
}

/// The sound of an area. Reading on is quick; another place is found by halves.
struct Sound<S> {
    image: Image<S>,
    packed: bool,
    first: u64,
    last: u64,
    /// The time that the first frame says.
    base: u64,
    /// The next sector to read.
    at: u64,
    sector: Box<Sector>,
    /// What is left of it: the frame that begins there, if one does, and the bytes.
    packets: VecDeque<(Option<u64>, usize, usize)>,
}

/// The packets of sound in a sector. A frame that begins comes with its time.
fn packets(sector: &Sector) -> VecDeque<(Option<u64>, usize, usize)> {
    let head = sector[0];
    let (many, times, packed) = (head >> 5, head >> 2 & 7, head & 1 == 1);
    let infos = 1 + 2 * usize::from(many);
    let each = if packed { 4 } else { 3 };
    let mut at = infos + each * usize::from(times);
    let mut time_at = infos;
    let mut all = VecDeque::new();
    for i in 0..usize::from(many) {
        let info = be16(sector, 1 + 2 * i);
        let (kind, size) = ((info >> 11 & 7) as u8, usize::from(info & 0x7ff));
        if at + size > SECTOR {
            break;
        }
        let begins = info >> 15 == 1;
        if kind == AUDIO {
            let mut frame = None;
            if begins && time_at + 3 <= SECTOR {
                frame = Some(time(&sector[time_at..]));
                time_at += each;
            }
            all.push_back((frame, at, size));
        }
        at += size;
    }
    all
}

impl<S: Read + Seek> Sound<S> {
    fn open(mut image: Image<S>, area: &Area) -> io::Result<Sound<S>> {
        let sector = image.read(area.first)?;
        let mut sound = Sound {
            image,
            packed: area.packed,
            first: area.first,
            last: area.last,
            base: 0,
            at: area.first,
            sector,
            packets: VecDeque::new(),
        };
        sound.base = (area.first..=area.last.min(area.first + 64))
            .find_map(|n| sound.begins(n))
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(sound)
    }

    /// The time of the first frame that begins in sector `n`.
    fn begins(&mut self, n: u64) -> Option<u64> {
        let sector = self.image.read(n).ok()?;
        packets(&sector).iter().find_map(|p| p.0)
    }

    /// How many frames there are.
    fn count(&mut self) -> u64 {
        let first = self.last.saturating_sub(256).max(self.first);
        for n in (first..=self.last).rev() {
            let Ok(sector) = self.image.read(n) else {
                continue;
            };
            if let Some(time) = packets(&sector).iter().filter_map(|p| p.0).next_back() {
                return (time + 1).saturating_sub(self.base);
            }
        }
        0
    }

    /// Goes to the last sector whose first frame is not after `wanted`.
    fn find(&mut self, wanted: u64) {
        let (mut low, mut high) = (self.first, self.last);
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            // The next one to begin, which for what is not compressed may be some sectors on.
            let time = (middle..=self.last.min(middle + 64)).find_map(|n| self.begins(n));
            match time {
                Some(t) if t <= wanted => low = middle,
                _ => high = middle - 1,
            }
        }
        self.at = low;
        self.packets.clear();
    }

    fn fill(&mut self) -> io::Result<bool> {
        while self.packets.is_empty() {
            if self.at > self.last {
                return Ok(false);
            }
            self.sector = self.image.read(self.at)?;
            self.packets = packets(&self.sector);
            self.at += 1;
        }
        Ok(true)
    }
}

impl<S: Read + Seek + Send + Sync> Frames for Sound<S> {
    fn frame(&mut self, n: u64, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        let wanted = n + self.base;
        let next = self.packets.front().and_then(|p| p.0);
        if next != Some(wanted) {
            self.find(wanted);
        }
        while self.fill()? {
            match self.packets[0].0 {
                Some(time) if time == wanted => break,
                // It is missing.
                Some(time) if time > wanted => return Ok(()),
                _ => self.packets.pop_front(),
            };
        }
        let mut begun = false;
        while self.fill()? {
            let (time, at, size) = self.packets[0];
            if time.is_some() && begun {
                break;
            }
            begun = true;
            out.extend_from_slice(&self.sector[at..at + size]);
            self.packets.pop_front();
        }
        Ok(())
    }

    fn is_packed(&self) -> bool {
        self.packed
    }
}

/// The sound of a disc as one run of plain DSD.
pub struct Opened {
    pub rate: u32,
    pub channels: u16,
    /// Of each channel.
    pub bytes: u64,
    pub stream: Box<dyn MediaSource>,
}

pub fn open(stream: Box<dyn MediaSource>) -> Result<Opened> {
    let image = Image::open(stream)?.ok_or_else(|| anyhow!("não é a imagem de um SACD"))?;
    let mut image = image;
    let area = Area::read(&mut image)?;
    let mut sound = Sound::open(image, &area)?;
    let count = sound.count();
    let channels = area.channels;
    Ok(Opened {
        rate: RATE,
        channels,
        bytes: count * u64::from(RATE / 8 / 75),
        stream: Box::new(Plain::new(sound, channels.into(), RATE, count)),
    })
}

/// The genres of the format, from the third on.
const GENRES: [&str; 28] = [
    "Adult Contemporary",
    "Alternative Rock",
    "Children's Music",
    "Classical",
    "Contemporary Christian",
    "Country",
    "Dance",
    "Easy Listening",
    "Erotic",
    "Folk",
    "Gospel",
    "Hip Hop",
    "Jazz",
    "Latin",
    "Musical",
    "New Age",
    "Opera",
    "Operetta",
    "Pop",
    "Rap",
    "Reggae",
    "Rock",
    "R&B",
    "Sound Effects",
    "Soundtrack",
    "Spoken Word",
    "World",
    "Blues",
];

/// The tracks of a disc. `None` when the file is the image of something else.
pub fn tracks(path: &Path) -> Result<Option<Vec<Track>>> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let Some(mut image) = Image::open(file)? else {
        return Ok(None);
    };
    let contents = image.read(CONTENTS)?;
    let names = image.read(CONTENTS + 1)?;
    let area = Area::read(&mut image)?;
    let base = Sound::open(image, &area)?.base;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let named = names.starts_with(b"SACDText");
    let name = |at: [usize; 2]| {
        let at = at.into_iter().map(|at| be16(&*names, at).into());
        at.filter(|_| named).find_map(|at| text(&names, at))
    };
    // That of the album comes first; some discs have only their own.
    let title = name([16, 32]).unwrap_or_else(|| stem.into_owned());
    let artist = name([18, 34]);
    let genre = (contents[43] as usize)
        .checked_sub(2)
        .and_then(|g| GENRES.get(g));
    let year = u32::from(be16(&*contents, 120));
    let many = u16::max(be16(&*contents, 16), 1);
    let disc = u32::from(be16(&*contents, 18)).clamp(1, many.into());
    let all: u64 = area.tracks.iter().map(|t| t.length).sum();
    let list = area.tracks.iter().enumerate();
    let tracks = list.filter(|(_, t)| t.length > 0).map(|(i, t)| {
        let number = i as u32 + 1;
        let start = t.start.saturating_sub(base) as u32;
        let part = Part {
            number,
            start,
            end: Some(start + t.length as u32),
        };
        let by = t.artist.clone().or(artist.clone());
        let by = by.unwrap_or_else(|| "Artista desconhecido".into());
        Track {
            id: TrackId::part_of(path, part),
            title: (t.title.clone()).unwrap_or_else(|| format!("Faixa {number:02}")),
            album: title.clone(),
            album_artist: artist.clone().unwrap_or_else(|| by.clone()),
            artist: by,
            genre: genre.map(|g| g.to_string()).unwrap_or_default(),
            year: (1900..2200).contains(&year).then_some(year),
            disc,
            number,
            seconds: t.length as f64 / 75.0,
            rate: RATE,
            bits: Some(1),
            kbps: RATE / 1000 * u32::from(area.channels),
            codec: crate::dsd::name(RATE),
            size: size * t.length / all.max(1),
            ..Track::default()
        }
    });
    Ok(Some(tracks.collect()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::Source;
    use crate::decode::tests::temp;
    use crate::dsd::tests::tone;
    use crate::source::{LocalFiles, MusicSource};
    use std::path::PathBuf;

    const FRAME: usize = 4704 * 2;

    /// A disc with two tracks, the second after `cut` frames.
    pub fn disc(name: &str, plain: &[u8], cut: u32, packed: bool) -> PathBuf {
        let frames: Vec<Vec<u8>> = (plain.as_chunks::<FRAME>().0.iter())
            .map(|f| match packed {
                true => crate::dst::tests::encode(f, 2),
                false => f.to_vec(),
            })
            .collect();
        let count = frames.len() as u32;
        let clock = |n: u32| [(n / 75 / 60) as u8, (n / 75 % 60) as u8, (n % 75) as u8, 0];
        let mut sectors: Vec<Sector> = vec![[0; SECTOR]; 600];
        let put = |s: &mut Sector, at: usize, b: &[u8]| s[at..at + b.len()].copy_from_slice(b);
        let s = &mut sectors[510];
        put(s, 0, b"SACDMTOC");
        put(s, 16, &[0, 1, 0, 1]);
        put(s, 43, &[14]);
        put(s, 64, &540u32.to_be_bytes());
        put(s, 84, &5u16.to_be_bytes());
        put(s, 120, &1999u16.to_be_bytes());
        let s = &mut sectors[511];
        put(s, 0, b"SACDText");
        put(s, 16, &[0, 60, 0, 80]);
        put(s, 60, b"Disco Azul\0");
        put(s, 80, b"Ana\0");
        let s = &mut sectors[541];
        put(s, 0, b"SACDTTxt");
        put(s, 8, &[0, 100, 0, 200]);
        put(s, 100, b"\x02\0\0\0\x01\x20Um\0\0\x02\x20Rui\0");
        put(s, 200, b"\x01\0\0\0\x01\x20Can\xe7\xe3o\0");
        let s = &mut sectors[542];
        put(s, 0, b"SACDTRL2");
        // The clock of this disc begins after two seconds.
        put(s, 8, &clock(150));
        put(s, 12, &clock(150 + cut));
        put(s, 1028, &clock(cut));
        put(s, 1032, &clock(count - cut));

        // The frames one after the other, in packets that end where the sector does.
        let (mut sector, mut packets, mut times) = (Vec::new(), Vec::new(), Vec::new());
        let each = if packed { 4 } else { 3 };
        let mut close = |data: &mut Vec<u8>, packets: &mut Vec<u16>, times: &mut Vec<[u8; 4]>| {
            let mut s = vec![(packets.len() << 5 | times.len() << 2) as u8 | u8::from(packed)];
            s.extend(packets.drain(..).flat_map(u16::to_be_bytes));
            s.extend(times.drain(..).flat_map(|t| t[..each].to_vec()));
            s.append(data);
            assert!(s.len() <= SECTOR);
            s.resize(SECTOR, 0);
            sectors.push(s.try_into().unwrap());
        };
        for (i, frame) in frames.iter().enumerate() {
            let (mut rest, mut begins) = (&frame[..], true);
            while !rest.is_empty() {
                let used = 1 + 2 * packets.len() + each * times.len() + sector.len();
                let room = SECTOR.saturating_sub(used + 2 + each);
                if room < 16 || packets.len() == 5 {
                    close(&mut sector, &mut packets, &mut times);
                    continue;
                }
                if begins {
                    times.push(clock(150 + i as u32));
                    // Something else between the frames.
                    packets.push(3 << 11 | 5);
                    sector.extend([9; 5]);
                }
                let take = rest.len().min(room - if begins { 7 } else { 0 });
                packets.push(u16::from(begins) << 15 | 2 << 11 | take as u16);
                sector.extend(&rest[..take]);
                (rest, begins) = (&rest[take..], false);
            }
        }
        close(&mut sector, &mut packets, &mut times);
        let last = sectors.len() as u32 - 1;
        let s = &mut sectors[540];
        put(s, 0, b"TWOCHTOC");
        put(s, 20, &[4, if packed { 0 } else { 2 }]);
        put(s, 32, &[2]);
        put(s, 69, &[2]);
        put(s, 72, &600u32.to_be_bytes());
        put(s, 76, &last.to_be_bytes());
        let path = temp(&format!("{name}.iso"));
        std::fs::write(&path, sectors.concat()).unwrap();
        path
    }

    fn sound(id: &TrackId, from: f64) -> Vec<i32> {
        let mut source = Source::open(LocalFiles.open(id).unwrap(), from).unwrap();
        let (mut all, mut block) = (Vec::new(), Vec::new());
        while source.next(&mut block).unwrap().is_some() {
            all.extend_from_slice(&block);
        }
        all
    }

    #[test]
    fn a_disc_plays_as_its_tracks_with_no_gap() {
        let [a, b] = [440.0, 990.0].map(|hz| tone(2_822_400, 0.2, hz, 0.4));
        let plain: Vec<u8> = a.iter().zip(&b).flat_map(|(a, b)| [*a, *b]).collect();
        let [_, whole] = crate::dsd::tests::files("sacd", RATE, &[a, b], "x");
        let whole = sound(&TrackId::local(&whole), 0.0);
        for packed in [false, true] {
            let path = disc(&format!("disc{packed}"), &plain, 6, packed);
            let tracks = tracks(&path).unwrap().unwrap();
            let names: Vec<_> = (tracks.iter())
                .map(|t| (&*t.title, &*t.artist, t.number, t.seconds))
                .collect();
            assert_eq!(names, [("Um", "Rui", 1, 0.08), ("Canção", "Ana", 2, 0.12)]);
            let first = &tracks[0];
            assert_eq!((&*first.album, &*first.album_artist), ("Disco Azul", "Ana"));
            assert_eq!((&*first.genre, first.year), ("Jazz", Some(1999)));
            assert_eq!((&*first.codec, first.bits), ("DSD64", Some(1)));
            let both = [sound(&tracks[0].id, 0.0), sound(&tracks[1].id, 0.0)];
            assert_eq!(both[0].len(), 88_200 * 2 * 2 / 25);
            assert!(both.concat() == whole, "{packed}");
            // Going back and forth finds the same.
            assert!(sound(&tracks[1].id, 0.06) == whole[(88_200 * 7 / 50) * 2..]);
        }
    }

    #[test]
    fn other_images_and_damage_are_told() {
        let path = temp("other.iso");
        std::fs::write(&path, vec![0; 600 * SECTOR]).unwrap();
        assert!(tracks(&path).unwrap().is_none());
        let plain = vec![0x69; FRAME * 8];
        let path = disc("cut", &plain, 3, false);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 6 * SECTOR]).unwrap();
        // What is missing at the end is an error or silence, not a panic.
        if let Ok(Some(tracks)) = tracks(&path) {
            let media = LocalFiles.open(&tracks[1].id).unwrap();
            let _ = Source::open(media, 0.0);
        }
        for at in [
            64,
            84,
            540 * SECTOR + 32,
            540 * SECTOR + 69,
            541 * SECTOR + 8,
        ] {
            let mut bad = whole.clone();
            bad[if at < SECTOR { at + 510 * SECTOR } else { at }] = 0xff;
            std::fs::write(&path, &bad).unwrap();
            let _ = tracks(&path);
        }
    }
}
