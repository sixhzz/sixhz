//! Files in DSD, the one-bit sound of the SACD: DSF and DFF. They are turned into PCM, or handed on
//! as they are to a DAC that takes DSD, either hidden in PCM samples (DoP) or plain (native).

use crate::decode::PcmFormat;
use crate::dst;
use anyhow::{Result, anyhow, bail};
use lofty::config::ParseOptions;

use lofty::file::TaggedFile;
use lofty::probe::Probe;
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::io::MediaSource;

pub const EXTENSIONS: [&str; 2] = ["dsf", "dff"];

/// How DSD goes to the DAC.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Way {
    #[default]
    Pcm,
    /// 16 bits of DSD in each 24-bit sample, under a mark that tells the DAC what they are.
    Dop,
    Native,
}

impl Way {
    pub const ALL: [(Way, &str); 3] = [
        (Way::Pcm, "Converter para PCM"),
        (Way::Dop, "DoP"),
        (Way::Native, "DSD nativo"),
    ];
}

/// DSD without sound: as many ones as zeros.
pub const SILENCE: u8 = 0x69;
/// The marks of DoP, which take turns.
const MARKS: [u8; 2] = [0x05, 0xFA];
/// Bytes of one channel read at a time, which is also the size of a block of a DSF file.
const BLOCK: usize = 4096;
/// No DSD is faster than this, 1024 times the rate of a CD.
const FASTEST: u32 = 49_152_000;

/// The name people know a rate of DSD by.
pub fn name(rate: u32) -> String {
    let base = if rate.is_multiple_of(44_100) {
        44_100
    } else {
        48_000
    };
    format!("DSD{}", rate / base)
}

/// The rate of the DSD that a format carries, unless it was turned into PCM.
pub fn raw_rate(format: PcmFormat) -> Option<u32> {
    match format.dsd? {
        Way::Pcm => None,
        Way::Dop => Some(format.rate * 16),
        Way::Native => Some(format.rate * 32),
    }
}

/// `frames` frames without sound, as samples. `odd` is the mark that comes next.
pub fn silence(way: Way, frames: usize, channels: usize, odd: &mut bool, out: &mut Vec<i32>) {
    let word = [SILENCE; 4];
    for _ in 0..frames {
        let sample = match way {
            Way::Pcm => 0,
            Way::Dop => marked(odd, [SILENCE; 2]),
            Way::Native => i32::from_be_bytes(word),
        };
        out.extend(std::iter::repeat_n(sample, channels));
    }
}

/// One sample of DoP for a frame. All channels of the frame have the same mark.
fn marked(odd: &mut bool, [a, b]: [u8; 2]) -> i32 {
    let mark = MARKS[usize::from(*odd)];
    *odd = !*odd;
    i32::from_be_bytes([mark, a, b, 0])
}

/// What the beginning of a file says.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Head {
    /// Bits a second in each channel.
    pub rate: u32,
    pub channels: u16,
    /// Where the sound begins in the file, and how many bytes each channel has.
    start: u64,
    bytes: u64,
    /// DSF: a block of each channel in turn, with the first bit at the bottom. DFF: a byte of each.
    blocks: bool,
    /// Where an ID3 tag is, and its size.
    tag: Option<(u64, u64)>,
    /// The sound is in DST, until this place in the file.
    packed: Option<u64>,
}

/// True for the first bytes of a file in DSD.
pub fn is_dsd(head: &[u8]) -> bool {
    head.starts_with(b"DSD ") || (head.starts_with(b"FRM8") && head.get(12..16) == Some(b"DSD "))
}

fn exact<const N: usize>(from: &mut dyn Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    (from.read_exact(&mut bytes)).map_err(|_| anyhow!("o arquivo DSD está incompleto"))?;
    Ok(bytes)
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le64(b: &[u8]) -> u64 {
    u64::from(le32(b)) | u64::from(le32(&b[4..])) << 32
}

impl Head {
    pub fn read<S: Read + Seek + ?Sized>(stream: &mut S) -> Result<Head> {
        let mut stream = stream;
        let size = stream.seek(SeekFrom::End(0))?;
        stream.rewind()?;
        let head = match &exact::<4>(&mut stream)? {
            b"DSD " => Head::dsf(&mut stream, size)?,
            b"FRM8" => Head::dff(&mut stream, size)?,
            _ => bail!("não é um arquivo DSD"),
        };
        let usual = head.rate.is_multiple_of(44_100) || head.rate.is_multiple_of(48_000);
        if !usual || !(2_800_000..=FASTEST).contains(&head.rate) {
            bail!("a taxa de {} Hz não é de DSD", head.rate);
        }
        if !(1..=8).contains(&head.channels) {
            bail!("o arquivo DSD tem {} canais", head.channels);
        }
        Ok(head)
    }

    fn dsf<S: Read + Seek>(stream: &mut S, size: u64) -> Result<Head> {
        // After the name: the size of this chunk and of the file, and where the tag is.
        let first = exact::<24>(stream)?;
        let tag = le64(&first[16..]);
        let format = exact::<52>(stream)?;
        if &format[..4] != b"fmt " || le32(&format[16..]) != 0 {
            bail!("o arquivo DSF não é de um tipo conhecido");
        }
        if le32(&format[44..]) as usize != BLOCK {
            bail!("o arquivo DSF tem blocos de um tamanho desconhecido");
        }
        let channels = u16::try_from(le32(&format[24..])).unwrap_or(0);
        let bits = le64(&format[36..]);
        stream.seek(SeekFrom::Start(28 + le64(&format[4..])))?;
        let data = exact::<12>(stream)?;
        if &data[..4] != b"data" {
            bail!("o arquivo DSF não tem som");
        }
        let start = stream.stream_position()?;
        let end = le64(&data[4..]).saturating_sub(12).min(size - start);
        Ok(Head {
            rate: le32(&format[28..]),
            channels,
            start,
            // The last block is filled up with zeros, which the number of bits leaves out.
            bytes: bits.div_ceil(8).min(end / u64::from(channels.max(1))),
            blocks: true,
            tag: (tag > 0 && tag < size).then(|| (tag, size - tag)),
            packed: None,
        })
    }

    fn dff<S: Read + Seek>(stream: &mut S, size: u64) -> Result<Head> {
        let first = exact::<12>(stream)?;
        if &first[8..] != b"DSD " {
            bail!("não é um arquivo DSD");
        }
        let (mut rate, mut channels, mut data, mut tag) = (0, 0, None, None);
        let mut frames = None;
        // Chunks one after the other, those of the properties inside one of them.
        let mut at = 16;
        while at + 12 <= size {
            stream.seek(SeekFrom::Start(at))?;
            let chunk = exact::<12>(stream)?;
            let long = u64::from_be_bytes(chunk[4..].try_into()?);
            let begin = at + 12;
            let inside = long.min(size - begin);
            match &chunk[..4] {
                b"PROP" => {
                    // Its kind, then its own chunks.
                    at = begin + 4;
                    continue;
                }
                b"FS  " => rate = u32::from_be_bytes(exact(stream)?),
                b"CHNL" => channels = u16::from_be_bytes(exact(stream)?),
                b"CMPR" if !matches!(&exact::<4>(stream)?, b"DSD " | b"DST ") => {
                    bail!("o arquivo DFF está comprimido de um jeito desconhecido");
                }
                b"DST " => {
                    // First of all it says how many frames there are.
                    let about = exact::<16>(stream)?;
                    if &about[..4] != b"FRTE" {
                        bail!("o arquivo DFF está danificado");
                    }
                    frames = Some(u32::from_be_bytes(about[12..].try_into()?));
                    data = Some((begin, inside));
                }
                b"DSD " => data = Some((begin, inside)),
                b"ID3 " => tag = Some((begin, inside)),
                _ => {}
            }
            // Chunks begin at even places.
            at = begin.saturating_add(long).saturating_add(long % 2);
        }
        let (start, bytes) = data.ok_or_else(|| anyhow!("o arquivo DFF não tem som"))?;
        let packed = frames.map(|_| start + bytes);
        let bytes = match frames {
            Some(n) => u64::from(n) * u64::from(rate / 8 / dst::FRAMES),
            None => bytes / u64::from(channels.max(1)),
        };
        Ok(Head {
            rate,
            channels,
            start,
            bytes,
            blocks: false,
            tag,
            packed,
        })
    }

    /// The sound of a file or of the image of a disc, and its head: what is in DST comes plain.
    fn open(mut stream: Box<dyn MediaSource>) -> Result<(Head, Box<dyn MediaSource>)> {
        if crate::sacd::is_disc(&mut *stream)? {
            let disc = crate::sacd::open(stream)?;
            let head = Head {
                rate: disc.rate,
                channels: disc.channels,
                start: 0,
                bytes: disc.bytes,
                blocks: false,
                tag: None,
                packed: None,
            };
            return Ok((head, disc.stream));
        }
        let mut head = Head::read(&mut *stream)?;
        let Some(end) = head.packed.take() else {
            return Ok((head, stream));
        };
        let frames = dst::Dff::open(stream, head.start, end)?;
        let count = frames.count();
        head.start = 0;
        head.bytes = count * u64::from(head.rate / 8 / dst::FRAMES);
        let plain = dst::Plain::new(frames, head.channels.into(), head.rate, count);
        Ok((head, Box::new(plain)))
    }

    pub fn seconds(&self) -> f64 {
        self.bytes as f64 * 8.0 / f64::from(self.rate)
    }

    pub fn kbps(&self) -> u32 {
        self.rate / 1000 * u32::from(self.channels)
    }
}

/// Reads the head of a file, when it is one of DSD.
pub fn head_of(path: &Path) -> Option<Result<Head>> {
    let extension = path.extension()?.to_string_lossy().to_lowercase();
    if !EXTENSIONS.contains(&extension.as_str()) {
        return None;
    }
    let open = || Head::read(&mut std::fs::File::open(path)?);
    Some(open())
}

/// The tags of any music file. Those of a DSD file are an ID3 tag like that of an MP3, which lofty
/// reads out of a small WAV file made for that.
pub fn tags(path: &Path, options: ParseOptions) -> Result<TaggedFile> {
    let Some(Ok(head)) = head_of(path) else {
        return Ok(Probe::open(path)?.options(options).read()?);
    };
    tags_in(&head, &mut std::fs::File::open(path)?, options)
}

/// The same for a file that is already open.
pub fn tags_in<S: Read + Seek>(
    head: &Head,
    file: &mut S,
    options: ParseOptions,
) -> Result<TaggedFile> {
    let mut tag = Vec::new();
    if let Some((at, size)) = head.tag {
        file.seek(SeekFrom::Start(at))?;
        file.take(size.min(64 << 20)).read_to_end(&mut tag)?;
    }
    if tag.len() % 2 == 1 {
        tag.push(0);
    }
    let mut wav = Vec::with_capacity(tag.len() + 64);
    wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0");
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&176_400u32.to_le_bytes());
    wav.extend_from_slice(b"\x04\0\x10\0data\x04\0\0\0\0\0\0\0");
    if !tag.is_empty() {
        wav.extend_from_slice(b"id3 ");
        wav.extend_from_slice(&(tag.len() as u32).to_le_bytes());
        wav.append(&mut tag);
    }
    let size = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&size.to_le_bytes());
    let probe = Probe::new(Cursor::new(wav)).options(options);
    Ok(probe.guess_file_type()?.read()?)
}

/// Turns the bits into samples: a low pass that keeps what is heard and leaves out the noise that
/// DSD has above it. It looks up whole bytes, so it costs little.
struct Filter {
    /// What each byte at each place of the window adds.
    tables: Vec<[f32; 256]>,
}

impl Filter {
    /// For one sample out of `factor` bits.
    fn new(factor: usize) -> Filter {
        // From 20 to 44 kHz at 88.2 kHz, with the noise 130 dB down.
        let bits = 32 * factor;
        let cut = 0.36 / factor as f64;
        let beta = 0.1102 * (130.0 - 8.7);
        let middle = (bits as f64 - 1.0) / 2.0;
        let mut taps: Vec<f64> = (0..bits)
            .map(|i| {
                let x = i as f64 - middle;
                let sinc = (TAU * cut * x).sin() / (PI * x);
                let edge = (1.0 - (x / (middle + 0.5)).powi(2)).max(0.0);
                sinc * bessel(beta * edge.sqrt())
            })
            .collect();
        let sum: f64 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        let table = |part: &[f64]| {
            std::array::from_fn(|byte| {
                let signed = |(i, t): (usize, &f64)| if byte & 0x80 >> i != 0 { *t } else { -t };
                part.iter().enumerate().map(signed).sum::<f64>() as f32
            })
        };
        Filter {
            tables: taps.chunks(8).map(table).collect(),
        }
    }

    fn sample(&self, window: &[u8]) -> i32 {
        let sum: f64 = (self.tables.iter().zip(window))
            .map(|(t, &b)| f64::from(t[usize::from(b)]))
            .sum();
        (sum * 2_147_483_648.0).round() as i32
    }
}

/// The modified Bessel function of the first kind, for the Kaiser window.
fn bessel(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..200 {
        term *= quarter / f64::from(k * k);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Gives the sound of a DSD file, as [`crate::decode::Source`] gives that of the others.
pub struct Reader {
    stream: Box<dyn MediaSource>,
    head: Head,
    format: PcmFormat,
    filter: Option<Filter>,
    /// Bytes of a channel that each frame goes ahead, that it needs, and that come before it.
    step: usize,
    width: usize,
    lead: usize,
    /// The next bytes of each channel, the first bit at the top, and where they begin.
    held: Vec<Vec<u8>>,
    from: i64,
    /// Bytes of each channel that were read.
    at: u64,
    raw: Vec<u8>,
    frame: u64,
    frames: u64,
    odd: bool,
}

impl Reader {
    /// `stream` must be seekable.
    pub fn open(stream: Box<dyn MediaSource>, seconds: f64, way: Way) -> Result<Reader> {
        let (head, stream) = Head::open(stream)?;
        let base = if head.rate.is_multiple_of(44_100) {
            88_200
        } else {
            96_000
        };
        let (rate, bits, step) = match way {
            Way::Pcm => (base, 24, (head.rate / base / 8) as usize),
            Way::Dop => (head.rate / 16, 24, 2),
            Way::Native => (head.rate / 32, 32, 4),
        };
        let filter = (way == Way::Pcm).then(|| Filter::new(step * 8));
        let width = filter.as_ref().map_or(step, |f| f.tables.len());
        let frames = head.bytes.div_ceil(step as u64);
        let mut reader = Reader {
            stream,
            format: PcmFormat {
                rate,
                channels: head.channels,
                bits: Some(bits),
                dsd: Some(way),
            },
            lead: if filter.is_some() { width / 2 } else { 0 },
            filter,
            step,
            width,
            held: vec![Vec::new(); usize::from(head.channels)],
            from: 0,
            at: 0,
            raw: Vec::new(),
            frame: ((seconds.max(0.0) * f64::from(rate)).round() as u64).min(frames),
            frames,
            odd: false,
            head,
        };
        reader.go()?;
        Ok(reader)
    }

    pub fn position(&self) -> u64 {
        self.frame
    }

    pub fn rate(&self) -> u32 {
        self.format.rate
    }

    pub fn seek(&mut self, frame: u64) -> Result<()> {
        self.frame = frame.min(self.frames);
        self.go()
    }

    /// Goes to the bytes that the next frame needs. Before the first one there is silence.
    fn go(&mut self) -> Result<()> {
        let first = self.frame as i64 * self.step as i64 - self.lead as i64;
        self.at = first.max(0) as u64 / BLOCK as u64 * BLOCK as u64;
        self.from = first.min(0) + self.at as i64;
        let before = first.min(0).unsigned_abs() as usize;
        for held in &mut self.held {
            held.clear();
            held.resize(before, SILENCE);
        }
        let place = self.head.start + self.at * u64::from(self.head.channels);
        self.stream.seek(SeekFrom::Start(place))?;
        Ok(())
    }

    /// Reads a block of each channel. After the end there is silence.
    fn more(&mut self) -> Result<()> {
        let channels = self.held.len();
        let left = (self.head.bytes - self.at).min(BLOCK as u64) as usize;
        if left == 0 {
            (self.held.iter_mut()).for_each(|h| h.resize(h.len() + BLOCK, SILENCE));
            return Ok(());
        }
        let want = if self.head.blocks { BLOCK } else { left } * channels;
        self.raw.resize(want, 0);
        let mut got = 0;
        while got < want {
            match self.stream.read(&mut self.raw[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(anyhow::Error::new(e).context("erro de leitura")),
            }
        }
        // A file cut short is silent from there on.
        self.raw[got..].fill(if self.head.blocks {
            SILENCE.reverse_bits()
        } else {
            SILENCE
        });
        for (c, held) in self.held.iter_mut().enumerate() {
            if self.head.blocks {
                let block = &self.raw[c * BLOCK..][..left];
                held.extend(block.iter().map(|b| b.reverse_bits()));
            } else {
                held.extend(self.raw.iter().skip(c).step_by(channels));
            }
        }
        self.at += left as u64;
        Ok(())
    }

    /// The next block, as interleaved samples. None at the end.
    pub fn next(&mut self, mut give: impl FnMut(i32)) -> Result<Option<PcmFormat>> {
        if self.frame >= self.frames {
            return Ok(None);
        }
        let (first, ready) = loop {
            let first = self.frame as i64 * self.step as i64 - self.lead as i64 - self.from;
            let first = first as usize;
            let have = self.held[0].len();
            if let Some(over) = have.checked_sub(first + self.width) {
                break (first, over / self.step + 1);
            }
            self.more()?;
        };
        let ready = (ready as u64).min(self.frames - self.frame) as usize;
        for frame in 0..ready {
            let window = first + frame * self.step..first + frame * self.step + self.width;
            let odd = self.odd;
            for held in &self.held {
                let window = &held[window.clone()];
                give(match &self.filter {
                    Some(filter) => filter.sample(window),
                    None if self.step == 2 => {
                        self.odd = odd;
                        marked(&mut self.odd, [window[0], window[1]])
                    }
                    None => i32::from_be_bytes([window[0], window[1], window[2], window[3]]),
                });
            }
        }
        let gone = first + ready * self.step;
        for held in &mut self.held {
            held.drain(..gone.min(held.len()));
        }
        self.from += gone as i64;
        self.frame += ready as u64;
        Ok(Some(self.format))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::temp;
    use lofty::prelude::*;
    use std::path::PathBuf;

    /// A tone in DSD, made by a modulator of the second order: the first bit at the top.
    pub fn tone(rate: u32, seconds: f64, hz: f64, loud: f64) -> Vec<u8> {
        let (mut a, mut b) = (0.0, 0.0);
        let bits = (f64::from(rate) * seconds) as usize / 32 * 32;
        let mut out = vec![0u8; bits / 8];
        for i in 0..bits {
            let x = loud * (TAU * hz * i as f64 / f64::from(rate)).sin();
            let bit = b >= 0.0;
            let back = if bit { 1.0 } else { -1.0 };
            a += x - back;
            b += a - back;
            if bit {
                out[i / 8] |= 0x80 >> (i % 8);
            }
        }
        out
    }

    /// Both kinds of file with these channels, and the same tag in each.
    pub fn files(name: &str, rate: u32, channels: &[Vec<u8>], title: &str) -> [PathBuf; 2] {
        let mut tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
        tag.set_title(title.into());
        tag.set_artist("Ana".into());
        let mut id3 = Vec::new();
        (tag.dump_to(&mut id3, Default::default())).unwrap();

        let bytes = channels[0].len();
        let blocks = bytes.div_ceil(BLOCK);
        let data = blocks * BLOCK * channels.len();
        let mut dsf = b"DSD ".to_vec();
        dsf.extend(28u64.to_le_bytes());
        dsf.extend((92 + data as u64 + id3.len() as u64).to_le_bytes());
        dsf.extend((92 + data as u64).to_le_bytes());
        dsf.extend(b"fmt ");
        dsf.extend(52u64.to_le_bytes());
        for n in [1, 0, 2, channels.len() as u32, rate, 1] {
            dsf.extend(n.to_le_bytes());
        }
        dsf.extend((bytes as u64 * 8).to_le_bytes());
        dsf.extend((BLOCK as u32).to_le_bytes());
        dsf.extend([0; 4]);
        dsf.extend(b"data");
        dsf.extend((12 + data as u64).to_le_bytes());
        for i in 0..blocks {
            for c in channels {
                let part = &c[i * BLOCK..bytes.min((i + 1) * BLOCK)];
                dsf.extend(part.iter().map(|b| b.reverse_bits()));
                dsf.resize(dsf.len() + BLOCK - part.len(), 0);
            }
        }
        dsf.extend(&id3);

        let chunk = |name: &[u8], data: &[u8]| {
            let mut all = name.to_vec();
            all.extend((data.len() as u64).to_be_bytes());
            all.extend(data);
            all.resize(all.len() + data.len() % 2, 0);
            all
        };
        let mut about = b"SND ".to_vec();
        about.extend(chunk(b"FS  ", &rate.to_be_bytes()));
        let mut names = (channels.len() as u16).to_be_bytes().to_vec();
        names.extend(channels.iter().flat_map(|_| *b"SLFT"));
        about.extend(chunk(b"CHNL", &names));
        about.extend(chunk(b"CMPR", b"DSD \x0enot compressed\0"));
        let mixed: Vec<u8> = (0..bytes)
            .flat_map(|i| channels.iter().map(move |c| c[i]))
            .collect();
        let mut form = b"DSD ".to_vec();
        form.extend(chunk(b"FVER", &[1, 5, 0, 0]));
        form.extend(chunk(b"PROP", &about));
        form.extend(chunk(b"DSD ", &mixed));
        form.extend(chunk(b"ID3 ", &id3));
        let dff = chunk(b"FRM8", &form);

        [("dsf", dsf), ("dff", dff)].map(|(ext, bytes)| {
            let path = temp(&format!("{name}.{ext}"));
            std::fs::write(&path, bytes).unwrap();
            path
        })
    }

    fn all(path: &Path, seconds: f64, way: Way) -> (Vec<i32>, PcmFormat) {
        let file = Box::new(std::fs::File::open(path).unwrap());
        let mut reader = Reader::open(file, seconds, way).unwrap();
        let mut out = Vec::new();
        let mut format = None;
        while let Some(f) = reader.next(|s| out.push(s)).unwrap() {
            format = Some(f);
        }
        (out, format.unwrap())
    }

    /// How loud `hz` is, and all the rest, as parts of full scale.
    fn parts(samples: &[i32], rate: u32, hz: f64) -> (f64, f64) {
        let turn = TAU * hz / f64::from(rate);
        let n = samples.len() as f64;
        let x = |s: &i32| f64::from(*s) / 2_147_483_648.0;
        let (mut re, mut im, mut power) = (0.0, 0.0, 0.0);
        for (i, s) in samples.iter().enumerate() {
            re += x(s) * (turn * i as f64).cos();
            im += x(s) * (turn * i as f64).sin();
            power += x(s) * x(s);
        }
        let tone = 2.0 * (re * re + im * im).sqrt() / n;
        (tone, (power / n - tone * tone / 2.0).max(0.0).sqrt())
    }

    #[test]
    fn a_tone_comes_out_of_both_kinds_of_file_at_its_level_and_place() {
        for rate in [2_822_400, 5_644_800, 3_072_000] {
            let left = tone(rate, 0.25, 1000.0, 0.5);
            let right = tone(rate, 0.25, 3000.0, 0.25);
            for path in files(&format!("tone{rate}"), rate, &[left, right], "Tom") {
                let (out, format) = all(&path, 0.0, Way::Pcm);
                let base = if rate == 3_072_000 { 96_000 } else { 88_200 };
                assert_eq!((format.rate, format.channels), (base, 2));
                assert_eq!(format.dsd, Some(Way::Pcm));
                assert_eq!(out.len(), base as usize / 4 * 2, "{path:?}");
                for (c, hz, loud) in [(0, 1000.0, 0.5), (1, 3000.0, 0.25)] {
                    let one: Vec<i32> = out.iter().skip(c).step_by(2).copied().collect();
                    let (heard, _) = parts(&one, base, hz);
                    assert!((heard - loud).abs() < 0.004, "{rate} {c}: {heard}");
                    // The first quarter of the wave has its top where it should.
                    let quarter = (f64::from(base) / hz / 4.0) as usize;
                    let at = f64::from(one[quarter]) / 2_147_483_648.0;
                    assert!((at - loud).abs() < 0.03, "{rate} {c}: {at}");
                }
                // From a later point it is the same sound.
                let (late, _) = all(&path, 0.1, Way::Pcm);
                let skip = base as usize / 10 * 2;
                assert!(late == out[skip..], "{path:?}");
                assert!(all(&path, 0.2499, Way::Pcm).0.len() < 40);
            }
        }
    }

    #[test]
    fn the_filter_keeps_what_is_heard_and_stops_the_noise() {
        let filter = Filter::new(32);
        let taps: Vec<f64> = (filter.tables.iter())
            .flat_map(|t| (0..8).map(move |i| f64::from(t[0x80 >> i] - t[0]) / 2.0))
            .collect();
        let at = |hz: f64| {
            let turn = TAU * hz / 2_822_400.0;
            let sum = |f: fn(f64) -> f64| -> f64 {
                (taps.iter().enumerate())
                    .map(|(i, t)| t * f(turn * i as f64))
                    .sum()
            };
            20.0 * sum(f64::cos).hypot(sum(f64::sin)).log10()
        };
        for hz in [20.0, 1000.0, 10_000.0, 20_000.0] {
            assert!(at(hz).abs() < 0.01, "{hz}: {}", at(hz));
        }
        for hz in [44_100.0, 60_000.0, 88_200.0, 500_000.0] {
            assert!(at(hz) < -120.0, "{hz}: {}", at(hz));
        }
    }

    #[test]
    fn the_bits_pass_unchanged_in_dop_and_native() {
        let bytes: Vec<u8> = (0..BLOCK * 2 + 6).map(|i| (i * 7 % 251) as u8).collect();
        let other: Vec<u8> = bytes.iter().map(|b| !b).collect();
        for path in files("raw", 2_822_400, &[bytes.clone(), other.clone()], "Bits") {
            let (dop, format) = all(&path, 0.0, Way::Dop);
            assert_eq!((format.rate, format.bits), (176_400, Some(24)));
            assert_eq!(raw_rate(format), Some(2_822_400));
            for (i, frame) in dop.chunks(2).enumerate() {
                for (s, bytes) in frame.iter().zip([&bytes, &other]) {
                    let [mark, a, b, zero] = s.to_be_bytes();
                    assert_eq!((mark, zero), (MARKS[i % 2], 0), "frame {i}");
                    assert_eq!([a, b], bytes[2 * i..2 * i + 2]);
                }
            }
            assert_eq!(dop.len(), bytes.len());
            let (native, format) = all(&path, 0.0, Way::Native);
            assert_eq!((format.rate, format.bits), (88_200, Some(32)));
            let mut back: Vec<u8> = (native.chunks(2))
                .flat_map(|f| f[0].to_be_bytes())
                .collect();
            // The last word is filled up with silence.
            assert_eq!(back.split_off(bytes.len()), [SILENCE; 2]);
            assert!(back == bytes);
        }
    }

    #[test]
    fn the_tags_and_the_length_are_read() {
        let sound = tone(2_822_400, 0.5, 440.0, 0.5);
        for path in files("tags", 2_822_400, &[sound.clone(), sound], "Canção") {
            let track = crate::library::read(&path).unwrap_or_else(|_| panic!("{path:?}"));
            assert_eq!((&*track.title, &*track.artist), ("Canção", "Ana"));
            assert_eq!((&*track.codec, track.bits), ("DSD64", Some(1)));
            assert_eq!(track.quality(), "DSD64");
            assert!((track.seconds - 0.5).abs() < 0.001, "{}", track.seconds);
            assert!(track.hi_res());
        }
        assert_eq!(name(11_289_600), "DSD256");
        assert_eq!(name(6_144_000), "DSD128");
    }

    #[test]
    fn what_is_damaged_or_compressed_is_refused() {
        let sound = tone(2_822_400, 0.1, 440.0, 0.5);
        let [dsf, dff] = files("bad", 2_822_400, &[sound.clone(), sound], "x");
        for path in [&dsf, &dff] {
            let whole = std::fs::read(path).unwrap();
            for size in [0, 3, 20, 60, 90, 95, 130, 170] {
                let _ = Head::read(&mut Cursor::new(&whole[..size.min(whole.len())]));
            }
            // Cut in the middle of the sound it plays what is there.
            std::fs::write(path, &whole[..whole.len() / 2]).unwrap();
            assert!(!all(path, 0.0, Way::Pcm).0.is_empty());
            let mut bytes = whole.clone();
            for at in 0..bytes.len().min(200) {
                let was = std::mem::replace(&mut bytes[at], 0xFF);
                let _ = Head::read(&mut Cursor::new(&bytes));
                bytes[at] = was;
            }
        }
        let mut whole = std::fs::read(&dff).unwrap();
        let at = whole.windows(4).position(|w| w == b"CMPR").unwrap() + 12;
        whole[at..at + 4].copy_from_slice(b"ZIP ");
        let error = Head::read(&mut Cursor::new(&whole)).unwrap_err();
        assert!(error.to_string().contains("comprimido"));
    }
}
