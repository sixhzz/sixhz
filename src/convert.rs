//! Converts music files to another format, with their tags and cover. The originals are only read,
//! nothing is written over, and a lossless copy is decoded again to see that every sample arrived.

use crate::decode::{PcmFormat, Source, guarded};
use crate::effect::{Effect, Warp};
use crate::files::clean;
use crate::library::Track;
use crate::resample::Resampler;
use crate::source::{Media, Sources};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use eframe::egui::Context;
use flacenc::bitsink::ByteSink;
use flacenc::component::{BitRepr, Frame, FrameHeader, FrameOffset, StreamInfo};
use flacenc::config::Encoder;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Fill, FrameBuf};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{Tag, TagType};
use mp3lame_encoder::{Bitrate, FlushGap, InterleavedPcm, MonoPcm, Quality, VbrMode};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Mp3,
    Flac,
    Wav,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Mp3, Format::Flac, Format::Wav];

    pub fn name(self) -> &'static str {
        ["MP3", "FLAC", "WAV"][self as usize]
    }

    fn extension(self) -> &'static str {
        ["mp3", "flac", "wav"][self as usize]
    }

    pub fn about(self) -> &'static str {
        match self {
            Format::Mp3 => "Menor, com perda. Toca em qualquer aparelho.",
            Format::Flac => "Sem perda, perto da metade do WAV.",
            Format::Wav => "Sem perda e sem compressão. Ocupa mais espaço.",
        }
    }
}

/// How an MP3 is made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rate {
    #[default]
    Variable,
    Kbps320,
    Kbps192,
}

impl Rate {
    pub const ALL: [(Rate, &str); 3] = [
        (Rate::Variable, "V0 (cerca de 245 kbps)"),
        (Rate::Kbps320, "320 kbps"),
        (Rate::Kbps192, "192 kbps"),
    ];
}

/// For what has no loss: whether it goes down to the quality of a CD.
pub const DEPTHS: [(bool, &str); 2] = [(false, "Igual ao original"), (true, "De CD (16 bits)")];
pub const PROMISE: &str = "Os arquivos originais não são mudados. As cópias levam as informações \
                           e a capa, e as sem perda são conferidas amostra por amostra.";

/// What the listener chose, kept for the next time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub format: Format,
    pub mp3: Rate,
    /// Lossless files go down to 16 bits and 44.1 or 48 kHz.
    pub cd: bool,
    /// The speed and the reverb of the copies.
    pub effect: Effect,
}

impl Choice {
    /// What is worth knowing before these are converted.
    pub fn warning(self, tracks: &[Arc<Track>]) -> Option<&'static str> {
        let lossy = tracks.iter().any(|t| t.bits.is_none());
        match self.format {
            Format::Mp3 if lossy => Some(
                "Há músicas que já têm perda, como MP3 e AAC. Cada nova conversão com perda piora \
                 um pouco o som.",
            ),
            Format::Flac | Format::Wav if lossy => Some(
                "Há músicas com perda, como MP3 e AAC. Elas ficam maiores, mas o som não melhora.",
            ),
            _ => None,
        }
    }

    /// The rate and the bits of the new file.
    fn target(self, from: PcmFormat) -> (u32, u32) {
        let rate = match from.rate {
            r if self.format != Format::Mp3 && !self.cd => r,
            r if matches!(r, 8_000 | 11_025 | 12_000 | 16_000 | 22_050 | 24_000) => r,
            r if matches!(r, 32_000 | 44_100 | 48_000) => r,
            r if r % 11_025 == 0 => 44_100,
            _ => 48_000,
        };
        // A lossy file has no depth of its own: more than 16 bits would only keep its noise.
        let bits = match from.bits {
            Some(b) if b > 16 && !self.cd => 24,
            _ => 16,
        };
        (rate, bits)
    }
}

/// Whether these can be converted: files of this device, also inside an album kept whole.
pub fn fits(tracks: &[Arc<Track>]) -> bool {
    !tracks.is_empty() && tracks.iter().all(|t| t.id.file().is_some())
}

/// Samples as whole numbers of `bits` bits, dithered when some are left out.
struct Rounder {
    shift: u32,
    dither: bool,
    seed: u64,
}

impl Rounder {
    fn new(bits: u32, dither: bool) -> Rounder {
        Rounder {
            shift: 32 - bits,
            dither,
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }

    fn noise(&mut self) -> i64 {
        // xorshift64*: even, and the same in every run.
        self.seed ^= self.seed >> 12;
        self.seed ^= self.seed << 25;
        self.seed ^= self.seed >> 27;
        let random = self.seed.wrapping_mul(0x2545_f491_4f6c_dd1d);
        (random >> (64 - self.shift)) as i64
    }

    fn round(&mut self, samples: &mut [i32]) {
        let top = i64::from(i32::MAX) >> self.shift;
        for s in samples {
            let mut v = i64::from(*s);
            if self.dither {
                v += self.noise() - self.noise() + (1 << (self.shift - 1));
            }
            *s = (v >> self.shift).clamp(-top - 1, top) as i32;
        }
    }
}

/// A number that names these samples: two files with the same one sound the same.
struct Seal(md5::Context, u64);

impl Seal {
    fn new() -> Seal {
        Seal(md5::Context::new(), 0)
    }

    /// As a FLAC file keeps it: little endian, in whole bytes.
    fn add(&mut self, samples: &[i32], bits: u32) {
        let bytes = bits.div_ceil(8) as usize;
        let mut all = Vec::with_capacity(samples.len() * bytes);
        for s in samples {
            all.extend_from_slice(&s.to_le_bytes()[..bytes]);
        }
        self.0.consume(&all);
        self.1 += samples.len() as u64;
    }

    fn done(self) -> ([u8; 16], u64) {
        (self.0.finalize().0, self.1)
    }
}

const BLOCK: usize = 4096;
/// The highest rate that flacenc takes, though FLAC goes further.
const FLACENC_MOST: u32 = 96_000;
/// One that a frame has no way to say, so that it sends the decoder to the head of the file.
const UNSAID: u32 = 95_999;

struct Flac {
    file: BufWriter<File>,
    settings: Verified<Encoder>,
    /// With a rate of its own: see [`UNSAID`].
    info: StreamInfo,
    block: FrameBuf,
    rate: u32,
    /// Interleaved samples that do not fill a block yet.
    rest: Vec<i32>,
    frames: usize,
    samples: u64,
    /// The smallest and the largest frame, in bytes.
    sizes: (usize, usize),
}

impl Flac {
    fn new(mut file: BufWriter<File>, rate: u32, channels: usize, bits: u32) -> Result<Flac> {
        let odd = |e| anyhow!("o FLAC não aceita este formato ({e})");
        let settings = Encoder::default().into_verified();
        let said = if rate > FLACENC_MOST { UNSAID } else { rate };
        let info = StreamInfo::new(said as usize, channels, bits as usize).map_err(odd)?;
        file.write_all(&[0; 42])?;
        Ok(Flac {
            file,
            settings: settings.map_err(|(_, e)| odd(e))?,
            info,
            block: FrameBuf::with_size(channels, BLOCK).map_err(odd)?,
            rate,
            rest: Vec::new(),
            frames: 0,
            samples: 0,
            sizes: (usize::MAX, 0),
        })
    }

    fn block(&mut self, samples: &[i32]) -> Result<()> {
        let channels = self.info.channels();
        let failed = |e: &dyn std::fmt::Display| anyhow!("o FLAC não pôde ser feito ({e})");
        (self.block.fill_interleaved(samples)).map_err(|e| failed(&e))?;
        let (settings, block, n) = (&self.settings, &self.block, self.frames);
        let mut frame = flacenc::encode_fixed_size_frame(settings, block, n, &self.info)
            .map_err(|e| failed(&e))?;
        let frames = samples.len() / channels;
        // A short one at the end leaves the rate to the head of the file.
        if self.rate > FLACENC_MOST && frames == BLOCK {
            let (head, parts) = frame.into_parts();
            let (ways, at) = (
                head.channel_assignment().clone(),
                FrameOffset::Frame(n as u32),
            );
            let bits = self.info.bits_per_sample();
            let head = FrameHeader::new(BLOCK, ways, bits, self.rate as usize, at)
                .map_err(|e| failed(&e))?;
            frame = Frame::new(head, parts.into_iter()).map_err(|e| failed(&e))?;
        }
        let mut out = ByteSink::with_capacity(frame.count_bits());
        frame.write(&mut out).map_err(|e| failed(&e))?;
        let bytes = out.as_slice();
        self.file.write_all(bytes)?;
        self.sizes = (self.sizes.0.min(bytes.len()), self.sizes.1.max(bytes.len()));
        self.frames += 1;
        self.samples += (samples.len() / channels) as u64;
        Ok(())
    }

    fn write(&mut self, samples: &[i32]) -> Result<()> {
        self.rest.extend_from_slice(samples);
        let size = BLOCK * self.info.channels();
        let mut all = std::mem::take(&mut self.rest);
        let whole = all.len() / size * size;
        for block in all[..whole].chunks(size) {
            self.block(block)?;
        }
        all.drain(..whole);
        self.rest = all;
        Ok(())
    }

    fn finish(mut self, seal: [u8; 16]) -> Result<BufWriter<File>> {
        let rest = std::mem::take(&mut self.rest);
        if !rest.is_empty() {
            self.block(&rest)?;
        }
        // The name of the format, and the one block of facts, which is the last of its kind.
        let mut head = b"fLaC\x80\0\0\x22".to_vec();
        for _ in 0..2 {
            head.extend((BLOCK as u16).to_be_bytes());
        }
        for size in [self.sizes.0, self.sizes.1] {
            head.extend(&(size as u32).to_be_bytes()[1..]);
        }
        let facts = u64::from(self.rate) << 44
            | (self.info.channels() as u64 - 1) << 41
            | (self.info.bits_per_sample() as u64 - 1) << 36
            | self.samples & 0xf_ffff_ffff;
        head.extend(facts.to_be_bytes());
        head.extend(seal);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        Ok(self.file)
    }
}

struct Wav {
    file: BufWriter<File>,
    rate: u32,
    channels: usize,
    bits: u32,
    bytes: u64,
}

impl Wav {
    /// With the size of the samples, once it is known.
    fn head(&self) -> Vec<u8> {
        let (channels, bytes) = (self.channels as u16, (self.bits / 8) as u16);
        let more = self.channels > 2 || self.bits > 16;
        let size = if more { 40u32 } else { 16 };
        let data = self.bytes as u32;
        let mut head = b"RIFF".to_vec();
        head.extend((20 + size + data + (data & 1)).to_le_bytes());
        head.extend(b"WAVEfmt ");
        head.extend(size.to_le_bytes());
        head.extend(if more { 0xfffeu16 } else { 1 }.to_le_bytes());
        head.extend(channels.to_le_bytes());
        head.extend(self.rate.to_le_bytes());
        head.extend((self.rate * u32::from(channels * bytes)).to_le_bytes());
        head.extend((channels * bytes).to_le_bytes());
        head.extend((self.bits as u16).to_le_bytes());
        if more {
            // Where the speakers of 1 to 8 channels are, in the order of FLAC too.
            const PLACES: [u32; 8] = [0x4, 0x3, 0x7, 0x33, 0x37, 0x3f, 0x70f, 0x63f];
            head.extend(22u16.to_le_bytes());
            head.extend((self.bits as u16).to_le_bytes());
            head.extend(PLACES[(self.channels - 1).min(7)].to_le_bytes());
            head.extend(b"\x01\0\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71");
        }
        head.extend(b"data");
        head.extend(data.to_le_bytes());
        head
    }

    fn write(&mut self, samples: &[i32]) -> Result<()> {
        let bytes = (self.bits / 8) as usize;
        self.bytes += (samples.len() * bytes) as u64;
        ensure!(
            self.bytes < u64::from(u32::MAX) - 4096,
            "a música é longa demais para um WAV"
        );
        for s in samples {
            self.file.write_all(&s.to_le_bytes()[..bytes])?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<BufWriter<File>> {
        if self.bytes % 2 == 1 {
            self.file.write_all(&[0])?;
        }
        let head = self.head();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        Ok(self.file)
    }
}

struct Mp3 {
    file: BufWriter<File>,
    lame: mp3lame_encoder::Encoder,
    channels: usize,
    out: Vec<u8>,
}

impl Mp3 {
    fn new(file: BufWriter<File>, rate: u32, channels: usize, how: Rate) -> Result<Mp3> {
        ensure!(channels <= 2, "o MP3 só aceita mono e estéreo");
        let odd = |e| anyhow!("o MP3 não aceita este formato ({e})");
        let mut lame = mp3lame_encoder::Builder::new().context("falta memória")?;
        lame.set_sample_rate(rate).map_err(odd)?;
        lame.set_num_channels(channels as u8).map_err(odd)?;
        lame.set_quality(Quality::NearBest).map_err(odd)?;
        match how {
            Rate::Variable => {
                lame.set_vbr_mode(VbrMode::Mtrh).map_err(odd)?;
                lame.set_vbr_quality(Quality::Best).map_err(odd)?;
            }
            Rate::Kbps320 => lame.set_brate(Bitrate::Kbps320).map_err(odd)?,
            Rate::Kbps192 => lame.set_brate(Bitrate::Kbps192).map_err(odd)?,
        }
        // Where the music begins and ends, for albums without gaps.
        lame.set_to_write_vbr_tag(true).map_err(odd)?;
        Ok(Mp3 {
            file,
            lame: lame.build().map_err(odd)?,
            channels,
            out: Vec::new(),
        })
    }

    fn write(&mut self, samples: &[i32]) -> Result<()> {
        let failed = |e| anyhow!("o MP3 não pôde ser feito ({e})");
        for part in samples.chunks(BLOCK * self.channels) {
            self.out.clear();
            self.out.reserve(BLOCK * 5 / 4 + 7200);
            match self.channels {
                1 => self.lame.encode_to_vec(MonoPcm(part), &mut self.out),
                _ => self.lame.encode_to_vec(InterleavedPcm(part), &mut self.out),
            }
            .map_err(failed)?;
            self.file.write_all(&self.out)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<BufWriter<File>> {
        let failed = |e| anyhow!("o MP3 não pôde ser feito ({e})");
        self.out.clear();
        self.out.reserve(7200);
        (self.lame.flush_to_vec::<FlushGap>(&mut self.out)).map_err(failed)?;
        self.file.write_all(&self.out)?;
        // The first frame was left empty for what is only known at the end.
        self.out.clear();
        self.out.reserve(self.lame.lame_tag_size().max(2880));
        if self.lame.lame_tag_encode_to_vec(&mut self.out).is_some() {
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(&self.out)?;
        }
        Ok(self.file)
    }
}

enum Out {
    Flac(Box<Flac>),
    Wav(Wav),
    Mp3(Mp3),
}

/// What the new file must give back when it is decoded.
struct Made {
    seal: ([u8; 16], u64),
    bits: u32,
    rate: u32,
}

/// Writes the sound of `media` at `to`. `going` hears the seconds done, and says whether to go on.
fn encode(
    media: Media,
    choice: Choice,
    to: &Path,
    mut going: impl FnMut(f64) -> bool,
) -> Result<Made> {
    let mut source = Source::open(media, 0.0)?;
    let mut block: Vec<i32> = Vec::new();
    let format = loop {
        match source.next(&mut block)? {
            Some(_) if block.is_empty() => {}
            Some(format) => break format,
            None => bail!("o arquivo não tem som"),
        }
    };
    let channels = usize::from(format.channels);
    let (rate, bits) = choice.target(format);
    let mut change = match rate == format.rate {
        true => None,
        false => Some(
            Resampler::new(format.rate, rate, channels)
                .with_context(|| format!("não dá para passar de {} Hz", format.rate))?,
        ),
    };
    let mut warp = Warp::new(choice.effect, format.rate, format.channels);
    let kept = change.is_none() && warp.is_none();
    let exact = kept && format.bits.is_some_and(|b| b <= bits);
    let mut rounder = Rounder::new(bits, !exact);
    let file = BufWriter::with_capacity(1 << 18, File::create(to)?);
    let mut out = match choice.format {
        Format::Flac => Out::Flac(Box::new(Flac::new(file, rate, channels, bits)?)),
        Format::Wav => {
            let mut wav = Wav {
                file,
                rate,
                channels,
                bits,
                bytes: 0,
            };
            let head = wav.head();
            wav.file.write_all(&head)?;
            Out::Wav(wav)
        }
        Format::Mp3 => Out::Mp3(Mp3::new(file, rate, channels, choice.mp3)?),
    };
    let mut seal = Seal::new();
    let mut put = |samples: &mut [i32]| -> Result<()> {
        // LAME takes the samples as they are, with nothing rounded.
        if let Out::Mp3(mp3) = &mut out {
            return mp3.write(samples);
        }
        rounder.round(samples);
        seal.add(samples, bits);
        match &mut out {
            Out::Flac(flac) => flac.write(samples),
            Out::Wav(wav) => wav.write(samples),
            Out::Mp3(_) => Ok(()),
        }
    };
    loop {
        if let Some(warp) = &mut warp {
            block = warp.run(&block);
        }
        match &mut change {
            Some(r) => {
                r.push(&block);
                let mut samples = r.take(usize::MAX).to_vec();
                put(&mut samples)?;
            }
            None => put(&mut block)?,
        }
        if !going(source.position as f64 / f64::from(format.rate)) {
            bail!(Stopped);
        }
        match source.next(&mut block)? {
            Some(same) if same == format => {}
            Some(_) => bail!("o formato muda no meio do arquivo"),
            None => break,
        }
    }
    let mut tail = warp.map_or_else(Vec::new, |mut w| w.finish());
    if change.is_none() && !tail.is_empty() {
        put(&mut tail)?;
    }
    if let Some(r) = &mut change {
        r.push(&tail);
        r.finish();
        let mut samples = r.take(usize::MAX).to_vec();
        put(&mut samples)?;
    }
    let seal = seal.done();
    let mut file = match out {
        Out::Flac(flac) => flac.finish(seal.0)?,
        Out::Wav(wav) => wav.finish()?,
        Out::Mp3(mp3) => mp3.finish()?,
    };
    file.flush()?;
    Ok(Made { seal, bits, rate })
}

/// The listener stopped it.
#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a conversão foi parada")
    }
}

impl std::error::Error for Stopped {}

/// Decodes the new file. One without loss must have the very samples that were written.
fn check(path: &Path, format: Format, made: &Made, stop: &AtomicBool) -> Result<()> {
    let media = Media {
        stream: Box::new(File::open(path)?),
        extension: Some(format.extension().into()),
        part: None,
    };
    let wrong = || anyhow!("a cópia não ficou igual ao original");
    let mut source = Source::open(media, 0.0)?;
    let (mut seal, mut block) = (Seal::new(), Vec::new());
    while let Some(now) = source.next(&mut block)? {
        ensure!(now.rate == made.rate, wrong());
        if stop.load(Relaxed) {
            bail!(Stopped);
        }
        if format == Format::Mp3 {
            // Where it starts to play is enough: the rest is never the same.
            return Ok(());
        }
        block.iter_mut().for_each(|s| *s >>= 32 - made.bits);
        seal.add(&block, made.bits);
    }
    ensure!(seal.done() == made.seal, wrong());
    Ok(())
}

fn picture(bytes: Vec<u8>) -> Option<Picture> {
    let kind = match bytes.get(..4)? {
        b"\x89PNG" => MimeType::Png,
        [0xFF, 0xD8, ..] => MimeType::Jpeg,
        _ => return None,
    };
    let picture = Picture::unchecked(bytes)
        .pic_type(PictureType::CoverFront)
        .mime_type(kind);
    Some(picture.build())
}

/// The tags of the file, and what the library knows where they say nothing. A track inside a file
/// with others has only the latter: the tags there are of the whole album.
fn tag(track: &Track, sources: &Sources, choice: Choice) -> Tag {
    let format = choice.format;
    crate::library::allow_large_covers();
    let kind = match format {
        Format::Flac => TagType::VorbisComments,
        Format::Mp3 | Format::Wav => TagType::Id3v2,
    };
    let read = (track.id.path()).and_then(|p| crate::dsd::tags(p, ParseOptions::new()).ok());
    let found = read.and_then(|f| f.primary_tag().or(f.first_tag()).cloned());
    let mut tag = found.unwrap_or_else(|| Tag::new(kind));
    tag.re_map(kind);
    // These tell how the old file was made.
    for key in [
        ItemKey::EncoderSettings,
        ItemKey::EncoderSoftware,
        ItemKey::Length,
    ] {
        tag.remove_key(key);
    }
    let mut add = |key: ItemKey, text: String| {
        if !text.is_empty() && tag.get_string(key).is_none() {
            tag.insert_text(key, text);
        }
    };
    let number = |n: u32| match n {
        0 => String::new(),
        n => n.to_string(),
    };
    add(ItemKey::TrackTitle, track.title.clone());
    add(ItemKey::TrackArtist, track.artist.clone());
    add(ItemKey::AlbumTitle, track.album.clone());
    add(ItemKey::AlbumArtist, track.album_artist.clone());
    add(ItemKey::Genre, track.genre.clone());
    add(ItemKey::TrackNumber, number(track.number));
    add(ItemKey::DiscNumber, number(track.disc));
    if let Some(year) = track.year
        && tag.get_string(ItemKey::RecordingDate).is_none()
        && tag.get_string(ItemKey::Year).is_none()
    {
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
    }
    if choice.effect.is_on() {
        let title = tag.get_string(ItemKey::TrackTitle).unwrap_or_default();
        let title = format!("{title}{}", choice.effect.suffix());
        tag.insert_text(ItemKey::TrackTitle, title);
        // These were measured on the original, and the words come at other times.
        for key in [
            ItemKey::ReplayGainTrackGain,
            ItemKey::ReplayGainTrackPeak,
            ItemKey::ReplayGainAlbumGain,
            ItemKey::ReplayGainAlbumPeak,
            ItemKey::Bpm,
            ItemKey::IntegerBpm,
        ] {
            tag.remove_key(key);
        }
        for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
            let synced = |text| crate::words::parse_lrc(text).is_some();
            if tag.get_string(key).is_some_and(synced) {
                tag.remove_key(key);
            }
        }
    }
    if tag.picture_count() == 0
        && let Some(cover) = sources.cover(&track.id).and_then(picture)
    {
        tag.push_picture(cover);
    }
    tag
}

/// `<artist>\<album>\<number> <title>`, without an extension.
fn place(track: &Track, effect: Effect) -> PathBuf {
    let or = |text: &str, other: &str| match text.trim() {
        "" => other.to_string(),
        text => clean(text),
    };
    let artist = match track.album_artist.trim() {
        "" => &track.artist,
        _ => &track.album_artist,
    };
    let number = match (track.disc, track.number) {
        (_, 0) => String::new(),
        (0 | 1, n) => format!("{n:02} "),
        (disc, n) => format!("{disc}-{n:02} "),
    };
    // Long names would go over what a folder takes.
    let short = |name: String| {
        name.chars()
            .take(100)
            .collect::<String>()
            .trim()
            .to_string()
    };
    Path::new(&short(or(artist, "Artista desconhecido")))
        .join(short(or(&track.album, "Álbum desconhecido")))
        .join(short(or(
            &format!("{number}{}{}", track.title, effect.suffix()),
            "Sem título",
        )))
}

/// Gives the finished copy its place, with a number after the name when another file has it.
fn settle(made: &Path, to: &Path, name: &Path, extension: &str) -> Result<PathBuf> {
    let whole = to.join(name);
    let folder = whole.parent().context("a pasta não existe")?;
    std::fs::create_dir_all(folder).context("a pasta não pôde ser criada")?;
    let stem = whole.file_name().unwrap_or_default().to_string_lossy();
    for n in 1..1000 {
        let name = match n {
            1 => format!("{stem}.{extension}"),
            n => format!("{stem} ({n}).{extension}"),
        };
        let path = folder.join(name);
        // Takes the name, so that two copies at once never get the same one.
        match File::create_new(&path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("a pasta não deixa gravar"),
        }
        let moved = match std::fs::rename(made, &path) {
            Ok(()) => Ok(()),
            // On the phone the workshop is on another disk.
            Err(_) => std::fs::copy(made, &path).and_then(|_| std::fs::remove_file(made)),
        };
        if let Err(e) = moved {
            let _ = std::fs::remove_file(&path);
            return Err(e).context("a cópia não pôde ser gravada");
        }
        return Ok(path);
    }
    bail!("já há muitos arquivos com esse nome")
}

/// How far it is.
#[derive(Clone, Debug, Default)]
pub struct Going {
    pub all: usize,
    pub done: usize,
    /// The one that began last.
    pub now: String,
    /// From 0 to 1, over all of them.
    pub part: f32,
    /// The title and the reason of each that did not work.
    pub failed: Vec<(String, String)>,
    /// Bytes of the new files.
    pub size: u64,
    pub stopped: bool,
    pub over: bool,
}

impl Going {
    /// What to say at the end.
    pub fn summary(&self) -> String {
        let made = self.done - self.failed.len().min(self.done);
        let mut text = crate::widgets::count(made, "música convertida", "músicas convertidas");
        if self.stopped {
            text += ". Você parou antes do fim";
        }
        if let [(title, why), rest @ ..] = &self.failed[..] {
            text += &format!(". “{title}” não deu certo: {why}");
            if !rest.is_empty() {
                text += &format!(", e mais {}", rest.len());
            }
        }
        text
    }
}

struct Work {
    tracks: Vec<Arc<Track>>,
    sources: Sources,
    choice: Choice,
    to: PathBuf,
    /// Where files are while they are made.
    workshop: PathBuf,
    next: AtomicUsize,
    stop: AtomicBool,
    going: Mutex<Going>,
    /// The seconds done of each one at work.
    seconds: Mutex<Vec<f64>>,
}

impl Work {
    fn lock(&self) -> MutexGuard<'_, Going> {
        self.going.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn heard(&self, i: usize, seconds: f64) {
        let mut all = self.seconds.lock().unwrap_or_else(|e| e.into_inner());
        all[i] = seconds.min(self.tracks[i].seconds);
        let whole: f64 = self.tracks.iter().map(|t| t.seconds).sum();
        let part = all.iter().sum::<f64>() / whole.max(1.0);
        drop(all);
        self.lock().part = part.clamp(0.0, 1.0) as f32;
    }

    fn one(&self, i: usize) -> Result<u64> {
        let track = &self.tracks[i];
        let extension = self.choice.format.extension();
        std::fs::create_dir_all(&self.workshop).context("a pasta não pôde ser criada")?;
        let name = format!("sixhz-{}-{i}.{extension}", std::process::id());
        let made = self.workshop.join(name);
        let work = || {
            let going = |seconds| {
                self.heard(i, seconds);
                !self.stop.load(Relaxed)
            };
            let media = self.sources.open(&track.id)?;
            let sound = encode(media, self.choice, &made, going)?;
            let tag = tag(track, &self.sources, self.choice);
            (tag.save_to_path(&made, WriteOptions::default()))
                .context("as informações não puderam ser gravadas")?;
            check(&made, self.choice.format, &sound, &self.stop)?;
            let size = std::fs::metadata(&made)?.len();
            let name = place(track, self.choice.effect);
            settle(&made, &self.to, &name, extension)?;
            Ok(size)
        };
        let done = guarded(work);
        if done.is_err() {
            let _ = std::fs::remove_file(&made);
        }
        done
    }

    fn run(&self, ctx: &Context, tell: &Tell) {
        loop {
            let i = self.next.fetch_add(1, Relaxed);
            let Some(track) = self.tracks.get(i) else {
                return;
            };
            if self.stop.load(Relaxed) {
                return;
            }
            let mut going = self.lock();
            going.now.clone_from(&track.title);
            let (done, all) = (going.done, going.all);
            drop(going);
            tell(Some((&track.title, done, all)));
            ctx.request_repaint();
            let result = self.one(i);
            if matches!(&result, Err(e) if e.is::<Stopped>()) {
                return;
            }
            self.heard(i, f64::INFINITY);
            let mut going = self.lock();
            going.done += 1;
            match result {
                Ok(size) => going.size += size,
                Err(e) => {
                    crate::log::write(&format!("could not convert {}: {e:#}", track.id.as_str()));
                    going.failed.push((track.title.clone(), e.to_string()));
                }
            }
            drop(going);
            ctx.request_repaint();
        }
    }
}

/// Hears the title of the one that begins, how many are done and of how many; none at the end.
pub type Tell = dyn Fn(Option<(&str, usize, usize)>) + Send + Sync;

/// The conversion of some tracks, on threads of its own. It goes on when the window is closed.
pub struct Job {
    work: Arc<Work>,
    pub to: PathBuf,
}

impl Job {
    pub fn start(
        ctx: &Context,
        sources: Sources,
        tracks: Vec<Arc<Track>>,
        choice: Choice,
        to: &Path,
        workshop: &Path,
        tell: Box<Tell>,
    ) -> Job {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let threads = threads.clamp(1, 4).min(tracks.len().max(1));
        let work = Arc::new(Work {
            going: Mutex::new(Going {
                all: tracks.len(),
                ..Default::default()
            }),
            seconds: Mutex::new(vec![0.0; tracks.len()]),
            tracks,
            sources,
            choice,
            to: to.to_path_buf(),
            workshop: workshop.to_path_buf(),
            next: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let (all, ctx) = (work.clone(), ctx.clone());
        std::thread::spawn(move || {
            // What a conversion that was cut short left behind.
            for old in std::fs::read_dir(&all.workshop).into_iter().flatten() {
                if let Ok(old) = old
                    && old.file_name().to_string_lossy().starts_with("sixhz-")
                {
                    let _ = std::fs::remove_file(old.path());
                }
            }
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| all.run(&ctx, &*tell));
                }
            });
            let mut going = all.lock();
            going.stopped = all.stop.load(Relaxed);
            going.over = true;
            drop(going);
            tell(None);
            ctx.request_repaint();
        });
        Job {
            work,
            to: to.to_path_buf(),
        }
    }

    pub fn going(&self, ctx: &Context) -> Going {
        let going = self.work.lock().clone();
        if !going.over {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        going
    }

    pub fn stop(&self) {
        self.work.stop.store(true, Relaxed);
    }

    /// Stops it and waits until no file is half written, for when the app closes.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn end(&self) {
        self.stop();
        let start = std::time::Instant::now();
        while !self.work.lock().over && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{ffmpeg, noise, temp, write_wav};
    use crate::source::{LocalFiles, MusicSource as _, Part, TrackId};
    use std::time::Instant;

    fn convert(tracks: Vec<Arc<Track>>, choice: Choice, to: &Path) -> Going {
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let ctx = Context::default();
        let shop = to.join("oficina");
        let job = Job::start(&ctx, sources, tracks, choice, to, &shop, Box::new(|_| ()));
        let start = Instant::now();
        loop {
            let going = job.going(&ctx);
            if going.over {
                assert_eq!(std::fs::read_dir(&shop).map_or(0, |d| d.count()), 0);
                return going;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "{going:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn tune(rate: u32, seconds: usize, bits: u32) -> Vec<i32> {
        let n = rate as usize * seconds;
        let hiss = noise(n * 2, bits);
        (0..n * 2)
            .map(|i| {
                let t = (i / 2) as f64 / f64::from(rate);
                let wave = (t * 440.0 * std::f64::consts::TAU * (1 + i % 2) as f64).sin();
                let s = (wave * 0.5 * 2_147_483_648.0) as i32 + hiss[i] / 64;
                s >> (32 - bits) << (32 - bits)
            })
            .collect()
    }

    fn tagged(path: &Path) -> Arc<Track> {
        let mut art = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut art)
            .encode_image(&image::RgbImage::from_pixel(8, 8, image::Rgb([9, 200, 30])))
            .unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        for (key, text) in [
            (ItemKey::TrackTitle, "Maré: alta?"),
            (ItemKey::TrackArtist, "Ana"),
            (ItemKey::AlbumTitle, "Céu"),
            (ItemKey::AlbumArtist, "Ana e Bia"),
            (ItemKey::Genre, "Samba"),
            (ItemKey::TrackNumber, "3"),
            (ItemKey::RecordingDate, "1999"),
            (ItemKey::Composer, "Caio"),
            (ItemKey::ReplayGainTrackGain, "-7.10 dB"),
        ] {
            assert!(tag.insert_text(key, text.into()), "{key:?}");
        }
        tag.push_picture(picture(art).unwrap());
        tag.save_to_path(path, WriteOptions::default()).unwrap();
        Arc::new(crate::library::read(path).unwrap())
    }

    fn samples(path: &Path) -> (Vec<i32>, PcmFormat) {
        let media = LocalFiles.open(&TrackId::local(path)).unwrap();
        let mut source = Source::open(media, 0.0).unwrap();
        let (mut all, mut block, mut format) = (Vec::new(), Vec::new(), None);
        while let Some(f) = source.next(&mut block).unwrap() {
            format = Some(f);
            all.extend_from_slice(&block);
        }
        (all, format.unwrap())
    }

    const PLACE: &str = "Ana e Bia/Céu/03 Maré： alta？";

    #[test]
    fn lossless_copies_have_every_sample_the_tags_and_the_cover() {
        let dir = temp("convert-lossless");
        for (rate, bits) in [(44_100, 16), (96_000, 24), (192_000, 24), (176_400, 16)] {
            let (wav, music) = (dir.join(format!("{rate}.wav")), tune(rate, 1, bits));
            write_wav(&wav, &music, rate, 2, bits as u16);
            let track = tagged(&wav);
            for format in [Format::Flac, Format::Wav] {
                let to = dir.join(format!("{rate}-{}", format.name()));
                let choice = Choice {
                    format,
                    ..Default::default()
                };
                let going = convert(vec![track.clone()], choice, &to);
                assert!(going.failed.is_empty() && going.part > 0.99, "{going:?}");
                let new = to.join(PLACE).with_extension(format.extension());
                let (got, about) = samples(&new);
                assert_eq!((about.rate, about.bits), (rate, Some(bits)));
                assert!(got == music, "{rate} {format:?}");
                let now = crate::library::read(&new).unwrap();
                assert_eq!((now.title.as_str(), now.number), ("Maré: alta?", 3));
                assert_eq!((now.album.as_str(), now.year), ("Céu", Some(1999)));
                assert_eq!(now.genre, "Samba");
                assert!(LocalFiles.cover(&now.id).is_some());
                let tags = crate::dsd::tags(&new, ParseOptions::new()).unwrap();
                let tag = tags.primary_tag().unwrap();
                assert_eq!(tag.get_string(ItemKey::Composer), Some("Caio"));
                assert!(tag.get_string(ItemKey::ReplayGainTrackGain).is_some());
                if format == Format::Flac {
                    assert!(going.size < std::fs::metadata(&wav).unwrap().len());
                    // Another decoder, which also checks the numbers of each frame.
                    let name = new.to_str().unwrap();
                    ffmpeg(&[
                        "-xerror",
                        "-err_detect",
                        "crccheck",
                        "-i",
                        name,
                        "-f",
                        "null",
                        "-",
                    ]);
                }
            }
        }
    }

    #[test]
    fn hi_res_becomes_cd_quality_and_mp3_and_nothing_is_written_over() {
        let dir = temp("convert-smaller");
        let wav = dir.join("a.wav");
        write_wav(&wav, &tune(96_000, 2, 24), 96_000, 2, 24);
        let track = tagged(&wav);
        let before = std::fs::read(&wav).unwrap();
        let cd = Choice {
            format: Format::Flac,
            cd: true,
            ..Default::default()
        };
        assert!(convert(vec![track.clone()], cd, &dir).failed.is_empty());
        let (music, about) = samples(&dir.join(PLACE).with_extension("flac"));
        assert_eq!((about.rate, about.bits), (48_000, Some(16)));
        assert_eq!(music.len(), 48_000 * 2 * 2);
        for (mp3, _) in Rate::ALL {
            let choice = Choice {
                mp3,
                ..Default::default()
            };
            let going = convert(vec![track.clone()], choice, &dir);
            assert!(going.failed.is_empty(), "{going:?}");
        }
        for (name, kbps) in [("", 0), (" (2)", 320), (" (3)", 192)] {
            let new = dir.join(format!("{PLACE}{name}.mp3"));
            let now = crate::library::read(&new).unwrap();
            assert_eq!((now.rate, now.bits), (48_000, None));
            assert!(kbps == 0 || now.kbps.abs_diff(kbps) < 4, "{}", now.kbps);
            assert_eq!((now.artist.as_str(), now.genre.as_str()), ("Ana", "Samba"));
            assert!(LocalFiles.cover(&now.id).is_some());
            // The padding of the MP3 is left out: the length is the one of the original.
            let (music, _) = samples(&new);
            assert_eq!(music.len(), 48_000 * 2 * 2, "{name}");
            let power = |m: &[i32]| m.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
            let (_, all) = (0, power(&samples(&wav).0) / 2.0);
            let ratio = power(&music) / all;
            // LAME turns 192 kbps down by a quarter of a decibel, so that it does not clip.
            let least = if kbps == 192 { 0.93 } else { 0.98 };
            assert!((least..1.02).contains(&ratio), "{name}: {ratio}");
        }
        assert_eq!(std::fs::read(&wav).unwrap(), before);
    }

    #[test]
    fn a_slowed_copy_is_longer_and_says_so_in_its_name() {
        let dir = temp("convert-slowed");
        let wav = dir.join("a.wav");
        write_wav(&wav, &tune(44_100, 2, 16), 44_100, 2, 16);
        let track = tagged(&wav);
        for (format, reverb) in [(Format::Flac, 0), (Format::Mp3, 40)] {
            let choice = Choice {
                format,
                effect: Effect { speed: 80, reverb },
                ..Default::default()
            };
            let going = convert(vec![track.clone()], choice, &dir);
            assert!(going.failed.is_empty(), "{going:?}");
            let suffix = choice.effect.suffix();
            let new = dir.join(format!("{PLACE}{suffix}.{}", format.extension()));
            let now = crate::library::read(&new).unwrap();
            assert_eq!(now.title, format!("Maré: alta?{suffix}"));
            // Two seconds at 80%, and what is left of the reverb.
            let seconds = samples(&new).0.len() as f64 / 88_200.0;
            let long = if reverb == 0 { 2.5 } else { 5.5 };
            assert!((seconds - long).abs() < 0.01, "{seconds}");
            let tags = crate::dsd::tags(&new, ParseOptions::new()).unwrap();
            let tag = tags.primary_tag().unwrap();
            assert!(tag.get_string(ItemKey::ReplayGainTrackGain).is_none());
            assert_eq!(tag.get_string(ItemKey::Composer), Some("Caio"));
        }
    }

    #[test]
    fn a_track_of_an_album_in_one_file_comes_out_alone() {
        let dir = temp("convert-part");
        let (wav, music) = (dir.join("a.wav"), tune(44_100, 3, 16));
        write_wav(&wav, &music, 44_100, 2, 16);
        let part = Part {
            number: 2,
            start: 75,
            end: Some(150),
        };
        let track = Track {
            id: TrackId::part_of(&wav, part),
            title: "Meio".into(),
            artist: "Ana".into(),
            number: 2,
            disc: 2,
            seconds: 1.0,
            bits: Some(16),
            ..Default::default()
        };
        // One that is gone does not stop the others.
        let lost = Track {
            id: TrackId::local(&dir.join("perdida.flac")),
            title: "Perdida".into(),
            ..Default::default()
        };
        let choice = Choice {
            format: Format::Flac,
            ..Default::default()
        };
        let going = convert(vec![Arc::new(lost), Arc::new(track)], choice, &dir);
        assert_eq!((going.done, going.failed.len()), (2, 1));
        let said = going.summary();
        assert!(said.starts_with("1 música convertida. “Perdida”"), "{said}");
        let new = dir.join("Ana/Álbum desconhecido/2-02 Meio.flac");
        assert!(samples(&new).0 == music[88_200..176_400]);
        assert_eq!(crate::library::read(&new).unwrap().title, "Meio");
    }

    #[test]
    fn every_length_survives_and_silence_too() {
        let dir = temp("convert-lengths");
        let sources = Sources::new(vec![Box::new(LocalFiles)]);
        let choice = Choice {
            format: Format::Flac,
            ..Default::default()
        };
        for (n, channels) in [
            (1, 1),
            (63, 2),
            (4096, 1),
            (4097, 2),
            (9000, 6),
            (20_000, 1),
        ] {
            for quiet in [false, true] {
                let mut music = noise(n * channels, 24);
                if quiet {
                    music.fill(0);
                }
                let (wav, new) = (dir.join("a.wav"), dir.join("a.flac"));
                write_wav(&wav, &music, 48_000, channels as u16, 24);
                let media = sources.open(&TrackId::local(&wav)).unwrap();
                let made = encode(media, choice, &new, |_| true).unwrap();
                check(&new, Format::Flac, &made, &AtomicBool::new(false)).unwrap();
                assert!(samples(&new).0 == music, "{n} {channels} {quiet}");
            }
        }
        // A copy with one wrong sample is noticed.
        let media = sources.open(&TrackId::local(&dir.join("a.wav"))).unwrap();
        let mut made = encode(media, choice, &dir.join("a.flac"), |_| true).unwrap();
        made.seal.0[0] ^= 1;
        let said = check(
            &dir.join("a.flac"),
            Format::Flac,
            &made,
            &AtomicBool::new(false),
        );
        assert!(said.is_err());
    }
}
