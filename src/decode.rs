//! Turns an audio file into interleaved PCM.
//!
//! Samples travel as left-justified `i32`: a 16-bit sample sits in the top 16 bits, a 24-bit one
//! in the top 24. That is exact for every integer format up to 32 bits.

use crate::dsd::{self, Way};
use crate::source::Media;
use anyhow::{Result, anyhow};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use symphonia::core::audio::conv::ConvertibleSample;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_ALAC};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::FORMAT_ID_ISOMP4;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{MetadataOptions, RawValue};
use symphonia::core::units::{Time, TimeBase};

/// The shape of a PCM stream. Two tracks with the same format can play without a gap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PcmFormat {
    pub rate: u32,
    pub channels: u16,
    /// Bits that carry signal. `None` for lossy codecs, which have no bit depth of their own.
    pub bits: Option<u32>,
    /// The file is in DSD, and how the samples carry it.
    pub dsd: Option<Way>,
}

impl PcmFormat {
    /// DSD as it is: nothing may touch these samples, not even the volume.
    pub fn is_raw(self) -> bool {
        matches!(self.dsd, Some(Way::Dop | Way::Native))
    }
}

/// A damaged file can make a codec panic. That costs the file, not the thread that reads it.
pub fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow!("o arquivo está danificado")))
}

/// Keeps the cause behind the text, for [`is_unreachable`].
fn explain(what: &str, cause: Error) -> anyhow::Error {
    let text = format!("{what} ({cause})");
    anyhow::Error::new(cause).context(text)
}

/// True when the disk failed, and not what is in the file: later it may work.
pub fn is_unreachable(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref(),
        Some(Error::IoError(e)) if e.kind() != ErrorKind::UnexpectedEof
    )
}

/// ALAC keeps its bit depth in its own settings, which may have two headers before them.
fn alac_bits(mut settings: &[u8]) -> Option<u32> {
    for header in [b"frma", b"alac"] {
        if settings.get(4..8) == Some(header) {
            settings = settings.get(12..)?;
        }
    }
    let bits = *settings.get(5)?;
    (1..=32).contains(&bits).then_some(bits as u32)
}

/// Where an MP4 file says that the music of its first track begins, in frames.
fn mp4_start(stream: &mut dyn MediaSource) -> Option<u64> {
    let mut head = [0; 8];
    for name in [b"moov", b"trak", b"edts", b"elst"] {
        loop {
            stream.read_exact(&mut head).ok()?;
            let (size, kind) = head.split_at(4);
            if kind == name {
                break;
            }
            if name == b"moov" && stream.stream_position().ok()? == 8 && kind != b"ftyp" {
                return None;
            }
            let rest = match u32::from_be_bytes(size.try_into().ok()?) {
                // The real size follows.
                1 => {
                    stream.read_exact(&mut head).ok()?;
                    i64::from_be_bytes(head).checked_sub(16)?
                }
                size => size as i64 - 8,
            };
            if rest < 0 {
                return None;
            }
            stream.seek(SeekFrom::Current(rest)).ok()?;
        }
    }
    // The version, the number of edits, and then the length and the start of the first one.
    stream.read_exact(&mut head).ok()?;
    let start = if head[0] == 1 {
        let mut edit = [0; 16];
        stream.read_exact(&mut edit).ok()?;
        i64::from_be_bytes(edit[8..].try_into().ok()?)
    } else {
        stream.read_exact(&mut head).ok()?;
        i32::from_be_bytes(head[4..].try_into().ok()?) as i64
    };
    start.try_into().ok()
}

/// The start and the length of the music, as iTunes writes them: in hexadecimal, after a zero and
/// with the padding between them.
fn itunes_span(text: &str) -> Option<(u64, u64)> {
    let mut fields = text
        .split_whitespace()
        .map(|f| u64::from_str_radix(f, 16).ok());
    let start = fields.nth(1)??;
    let length = fields.nth(1)??;
    (length > 0).then_some((start, length))
}

/// AAC begins with silence that only gets the decoder going, and fills up its last packet. Albums
/// play without gaps if both are left out. Returns the first frame and the number of frames.
fn music_span(reader: &mut dyn FormatReader, frames: u64, start: Option<u64>) -> (u64, u64) {
    let tags = reader.metadata().current().map(|m| m.media.tags.clone());
    let named = tags.unwrap_or_default().into_iter().find_map(|t| {
        let itunes = t.raw.key.ends_with("iTunSMPB");
        match t.raw.value {
            RawValue::String(text) if itunes => itunes_span(&text),
            _ => None,
        }
    });
    if let Some((start, length)) = named
        && start.checked_add(length).is_some_and(|end| end <= frames)
    {
        return (start, length);
    }
    // With other tracks in the file, the start may be of another one.
    let alone = reader.tracks().len() == 1;
    let start = start.filter(|s| alone && *s < frames).unwrap_or(0);
    (start, frames - start)
}

pub struct Source {
    kind: Kind,
    pub position: u64,
    /// Of a track that is part of a file: the frames of the file where it begins and ends.
    span: Option<(u64, u64)>,
}

enum Kind {
    Coded(Box<Coded>),
    Dsd(Box<dsd::Reader>),
}

impl Source {
    /// A start after the end is not an error: there is just nothing left. DSD comes as PCM.
    pub fn open(media: Media, start_secs: f64) -> Result<Source> {
        Source::open_as(media, start_secs, Way::Pcm)
    }

    /// With DSD the way the output takes it.
    pub fn open_as(mut media: Media, start_secs: f64, way: Way) -> Result<Source> {
        let failed = |e: std::io::Error| explain("erro de leitura", e.into());
        let part = media.part;
        let start = if part.is_some() { 0.0 } else { start_secs };
        let kind = 'open: {
            if !media.stream.is_seekable() {
                break 'open None;
            }
            let mut head = Vec::new();
            (&mut media.stream)
                .take(16)
                .read_to_end(&mut head)
                .map_err(failed)?;
            media.stream.rewind().map_err(failed)?;
            // The image of a disc begins with nothing.
            let disc = head.starts_with(&[0; 8])
                && crate::sacd::is_disc(&mut *media.stream).map_err(failed)?;
            if !disc && !dsd::is_dsd(&head) {
                break 'open None;
            }
            let stream = std::mem::replace(&mut media.stream, Box::new(std::io::Cursor::new([])));
            let reader = dsd::Reader::open(stream, start, way)?;
            Some(Kind::Dsd(Box::new(reader)))
        };
        let kind = match kind {
            Some(kind) => kind,
            None => Kind::Coded(Box::new(Coded::open(media, start)?)),
        };
        let mut source = Source {
            position: 0,
            kind,
            span: None,
        };
        if let Some(part) = part {
            let rate = u64::from(source.rate());
            let frame = |at: u32| u64::from(at) * rate / 75;
            let (from, to) = (frame(part.start), part.end.map_or(u64::MAX, frame));
            let wanted = from + (start_secs.max(0.0) * rate as f64).round() as u64;
            source.span = Some((from, to));
            match &mut source.kind {
                // A quarter of a frame more, so that rounding cannot give the one before.
                Kind::Coded(c) if wanted > 0 => c.seek((wanted as f64 + 0.25) / rate as f64)?,
                Kind::Coded(_) => {}
                Kind::Dsd(reader) => reader.seek(wanted)?,
            }
        }
        source.position = source.place();
        Ok(source)
    }

    fn rate(&self) -> u32 {
        match &self.kind {
            Kind::Coded(c) => c.decoder.codec_params().sample_rate.unwrap_or(44_100),
            Kind::Dsd(reader) => reader.rate(),
        }
    }

    /// The next frame, from the start of the track.
    fn place(&self) -> u64 {
        let at = match &self.kind {
            Kind::Coded(coded) => coded.position,
            Kind::Dsd(reader) => reader.position(),
        };
        self.span
            .map_or(at, |(from, to)| at.min(to).saturating_sub(from))
    }

    pub fn is_dsd(&self) -> bool {
        matches!(self.kind, Kind::Dsd(_))
    }

    /// Decodes the next block into `out` (cleared first). `Ok(None)` means the track ended.
    pub fn next(&mut self, out: &mut Vec<i32>) -> Result<Option<PcmFormat>> {
        self.next_as(out)
    }

    /// The same with samples of another kind, such as floats, which may go over full scale.
    pub fn next_as<S: ConvertibleSample>(&mut self, out: &mut Vec<S>) -> Result<Option<PcmFormat>> {
        if self
            .span
            .is_some_and(|(from, to)| self.position >= to - from)
        {
            out.clear();
            return Ok(None);
        }
        let (format, after) = match &mut self.kind {
            Kind::Coded(coded) => (coded.next_as(out)?, coded.position),
            Kind::Dsd(reader) => {
                out.clear();
                let format = reader.next(|s| out.push(S::from_sample(s)))?;
                (format, reader.position())
            }
        };
        if let (Some((_, to)), Some(format)) = (self.span, format) {
            let over = after.saturating_sub(to) as usize * usize::from(format.channels);
            out.truncate(out.len().saturating_sub(over));
        }
        self.position = self.place();
        Ok(format)
    }
}

/// What symphonia decodes.
struct Coded {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    bits: Option<u32>,
    /// Frames in the file before the music begins, and how many are music if that is known.
    delay: u64,
    length: Option<u64>,
    /// Frames still to drop: the delay, or after a seek that landed before the target.
    skip: u64,
    position: u64,
}

impl Coded {
    fn open(mut media: Media, start_secs: f64) -> Result<Coded> {
        let mut mp4 = None;
        if media.stream.is_seekable() {
            mp4 = mp4_start(&mut *media.stream);
            media
                .stream
                .rewind()
                .map_err(|e| explain("erro de leitura", e.into()))?;
        }
        let mss = MediaSourceStream::new(media.stream, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = &media.extension {
            hint.with_extension(ext);
        }
        let mut reader = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| explain("formato não reconhecido", e))?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow!("o arquivo não tem áudio"))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| anyhow!("codec desconhecido"))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| explain("codec não suportado", e))?;
        let bits = match &params.extra_data {
            Some(settings) if params.codec == CODEC_ID_ALAC => alac_bits(settings),
            _ => params.bits_per_sample,
        };
        let (track_id, time_base) = (track.id, track.time_base);
        let aac = params.codec == CODEC_ID_AAC && reader.format_info().format == FORMAT_ID_ISOMP4;
        let frames = track.num_frames.filter(|n| aac && *n > 0);
        let span = frames.map(|n| music_span(&mut *reader, n, mp4));
        let delay = span.map_or(0, |s| s.0);
        let mut source = Coded {
            reader,
            decoder,
            track_id,
            time_base,
            bits,
            delay,
            length: span.map(|s| s.1),
            skip: delay,
            position: 0,
        };
        if start_secs > 0.0 {
            source.seek(start_secs)?;
        }
        Ok(source)
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        let rate = self.decoder.codec_params().sample_rate.unwrap_or(44_100) as f64;
        let time = Time::try_from_secs_f64(secs + self.delay as f64 / rate)
            .ok_or_else(|| anyhow!("posição inválida"))?;
        let to = SeekTo::Time {
            time,
            track_id: Some(self.track_id),
        };
        let landed = match self.reader.seek(SeekMode::Accurate, to) {
            Ok(landed) => landed,
            Err(Error::SeekError(SeekErrorKind::OutOfRange)) => {
                self.length = Some(0);
                return Ok(());
            }
            Err(e) => return Err(explain("não foi possível avançar", e)),
        };
        self.decoder.reset();
        let frames = |ts| match self.time_base {
            Some(tb) => (tb.calc_time_saturating(ts).as_secs_f64().max(0.0) * rate).round() as u64,
            None => ts.get().max(0) as u64,
        };
        let (wanted, actual) = (frames(landed.required_ts), frames(landed.actual_ts));
        self.skip = wanted.saturating_sub(actual);
        self.position = wanted.max(actual).saturating_sub(self.delay);
        Ok(())
    }

    fn next_as<S: ConvertibleSample>(&mut self, out: &mut Vec<S>) -> Result<Option<PcmFormat>> {
        loop {
            let left = self.length.map(|n| n.saturating_sub(self.position));
            if left == Some(0) {
                return Ok(None);
            }
            let packet = match self.reader.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(Error::ResetRequired) => return Ok(None),
                // Truncated files end here: keep what was already played.
                Err(Error::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(e) => return Err(explain("erro de leitura", e)),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(b) => b,
                Err(Error::DecodeError(_)) | Err(Error::IoError(_)) => continue,
                Err(e) => return Err(explain("erro de decodificação", e)),
            };
            let frames = buf.frames() as u64;
            if frames == 0 {
                // Vorbis keeps the first packet after a seek to itself: it is not there to skip.
                let rate = buf.spec().rate() as u64;
                let given = self.time_base.map_or(0, |tb| {
                    packet.dur.get() * tb.numer.get() as u64 * rate / tb.denom.get() as u64
                });
                self.skip = self.skip.saturating_sub(given);
                continue;
            }
            let format = PcmFormat {
                rate: buf.spec().rate(),
                channels: buf.spec().channels().count() as u16,
                bits: self.bits,
                dsd: None,
            };
            out.clear();
            buf.copy_to_vec_interleaved::<S>(out);
            let channels = format.channels as u64;
            if self.skip > 0 {
                let drop = self.skip.min(frames);
                out.drain(..(drop * channels) as usize);
                self.skip -= drop;
                if out.is_empty() {
                    continue;
                }
            }
            if let Some(left) = left {
                out.truncate((left * channels) as usize);
            }
            self.position += out.len() as u64 / channels;
            return Ok(Some(format));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::source::{LocalFiles, MusicSource, TrackId};

    /// A source whose audio makes the codec panic, as a damaged file can.
    pub struct Explodes;

    struct Bomb;

    impl std::io::Read for Bomb {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("a codec met something it did not expect")
        }
    }

    impl std::io::Seek for Bomb {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Ok(0)
        }
    }

    impl MediaSource for Bomb {
        fn is_seekable(&self) -> bool {
            false
        }

        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    impl MusicSource for Explodes {
        fn owns(&self, id: &TrackId) -> bool {
            id.as_str().starts_with("bomb:")
        }

        fn open(&self, _: &TrackId) -> Result<Media> {
            Ok(Media {
                stream: Box::new(Bomb),
                extension: None,
                part: None,
            })
        }

        fn cover(&self, _: &TrackId) -> Option<Vec<u8>> {
            None
        }
    }
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A repeatable noise signal: any lost, moved or rounded sample shows up.
    pub fn noise(n: usize, bits: u32) -> Vec<i32> {
        let mut x = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as i32) >> (32 - bits) << (32 - bits)
            })
            .collect()
    }

    pub fn write_wav(path: &Path, samples: &[i32], rate: u32, channels: u16, bits: u16) {
        let bytes = (bits / 8) as usize;
        let mut data = Vec::with_capacity(samples.len() * bytes);
        for s in samples {
            data.extend_from_slice(&s.to_le_bytes()[4 - bytes..]);
        }
        let align = channels * bits / 8;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&channels.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * align as u32).to_le_bytes());
        w.extend_from_slice(&align.to_le_bytes());
        w.extend_from_slice(&bits.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(&data);
        // A test that ended while this one made its samples may have taken the empty folder away.
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(path, w).unwrap();
    }

    /// What a test thread made, deleted when the thread ends, also when the test fails.
    struct Made(Vec<PathBuf>);

    impl Drop for Made {
        fn drop(&mut self) {
            for path in &self.0 {
                // A thread of the player may still hold a file for a moment.
                for _ in 0..20 {
                    let gone =
                        std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path));
                    if gone.is_ok() || !path.exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            if let Some(dir) = self.0.first().and_then(|p| p.parent()) {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }

    thread_local! {
        static MADE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Made(Vec::new())) };
    }

    /// A path in a folder of this test run. It is deleted when the test that asked for it ends.
    pub fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sixhz-test-{}", std::process::id()));
        // Another test may be taking the empty folder away at this moment.
        for _ in 0..100 {
            if std::fs::create_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let path = dir.join(name);
        MADE.with_borrow_mut(|made| {
            if !made.0.contains(&path) {
                made.0.push(path.clone());
            }
        });
        path
    }

    /// Converts with ffmpeg; `false` when it is not installed, so the test can be skipped.
    /// Any other failure is a failure of the test.
    pub fn ffmpeg(args: &[&str]) -> bool {
        let run = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error"])
            .args(args)
            .status();
        match run {
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => panic!("ffmpeg did not start: {e}"),
            Ok(status) => {
                assert!(status.success(), "ffmpeg failed: {args:?}");
                true
            }
        }
    }

    fn open(path: &Path, start: f64) -> Source {
        Source::open(LocalFiles.open(&TrackId::local(path)).unwrap(), start).unwrap()
    }

    fn decode_from(src: &mut Source) -> (Vec<i32>, Option<PcmFormat>) {
        let (mut all, mut block, mut format) = (Vec::new(), Vec::new(), None);
        while let Some(f) = src.next(&mut block).unwrap() {
            format = Some(f);
            all.extend_from_slice(&block);
        }
        (all, format)
    }

    fn decode_all(path: &Path, start: f64) -> (Vec<i32>, PcmFormat) {
        let (all, format) = decode_from(&mut open(path, start));
        (all, format.unwrap())
    }

    /// Converts `wav` to `out`; false when ffmpeg is not installed.
    fn convert(wav: &Path, out: &Path, args: &[&str]) -> bool {
        let (w, o) = (wav.to_str().unwrap(), out.to_str().unwrap());
        let all = [&["-i", w][..], args, &[o]].concat();
        let made = ffmpeg(&all);
        if !made {
            eprintln!("ffmpeg not found, skipping");
        }
        made
    }

    /// Silence and then a loud tone from `at`, so where the music begins can be measured.
    fn tone(frames: usize, at: usize) -> Vec<i32> {
        (0..frames)
            .flat_map(|i| {
                let t = i.saturating_sub(at) as f64 / 44_100.0;
                let v = (std::f64::consts::TAU * 1000.0 * t).sin() * 0.5 * i32::MAX as f64;
                let v = if i < at { 0 } else { v as i32 >> 16 << 16 };
                [v, v]
            })
            .collect()
    }

    /// The first frame louder than a quarter of the tone.
    fn onset(samples: &[i32]) -> usize {
        let loud = i32::MAX / 8;
        samples.iter().position(|s| s.abs() > loud).unwrap() / 2
    }

    #[test]
    fn wav_is_bit_exact() {
        for bits in [16, 24, 32] {
            let samples = noise(96_000, bits);
            let path = temp(&format!("exact{bits}.wav"));
            write_wav(&path, &samples, 96_000, 2, bits as u16);
            let (got, format) = decode_all(&path, 0.0);
            assert_eq!(format.rate, 96_000);
            assert_eq!(format.channels, 2);
            assert_eq!(format.bits, Some(bits));
            assert!(got == samples, "{bits}-bit WAV changed while decoding");
        }
    }

    #[test]
    fn flac_is_bit_exact_and_seeks_to_the_sample() {
        for (bits, fmt) in [(16, "s16"), (24, "s32")] {
            let samples = noise(2 * 96_000 * 3, bits);
            let wav = temp(&format!("f{bits}.wav"));
            let flac = temp(&format!("f{bits}.flac"));
            write_wav(&wav, &samples, 96_000, 2, bits as u16);
            let (w, f) = (wav.to_str().unwrap(), flac.to_str().unwrap());
            if !ffmpeg(&["-i", w, "-sample_fmt", fmt, "-c:a", "flac", f]) {
                eprintln!("ffmpeg not found, skipping");
                return;
            }
            let (got, format) = decode_all(&flac, 0.0);
            assert_eq!(format.bits, Some(bits));
            assert!(got == samples, "{bits}-bit FLAC changed while decoding");

            let (tail, _) = decode_all(&flac, 1.234);
            let first = (1.234f64 * 96_000.0).round() as usize * 2;
            assert!(tail == samples[first..], "seek missed the exact sample");
        }
    }

    #[test]
    fn mp3_has_no_padding_at_the_edges() {
        let samples = noise(2 * 44_100, 16);
        let (wav, mp3) = (temp("g.wav"), temp("g.mp3"));
        write_wav(&wav, &samples, 44_100, 2, 16);
        let (w, m) = (wav.to_str().unwrap(), mp3.to_str().unwrap());
        if !ffmpeg(&["-i", w, "-b:a", "320k", m]) {
            eprintln!("ffmpeg not found, skipping");
            return;
        }
        let (got, format) = decode_all(&mp3, 0.0);
        assert_eq!(format.bits, None);
        assert_eq!(got.len(), samples.len(), "encoder padding was not trimmed");
    }

    #[test]
    fn aiff_is_bit_exact_and_seeks_to_the_sample() {
        let samples = noise(2 * 48_000 * 2, 24);
        let (wav, aiff) = (temp("a.wav"), temp("a.aiff"));
        write_wav(&wav, &samples, 48_000, 2, 24);
        if !convert(&wav, &aiff, &["-c:a", "pcm_s24be"]) {
            return;
        }
        let (got, format) = decode_all(&aiff, 0.0);
        assert_eq!((format.rate, format.bits), (48_000, Some(24)));
        assert!(got == samples, "AIFF changed while decoding");
        let (tail, _) = decode_all(&aiff, 1.5);
        assert!(
            tail == samples[2 * 72_000..],
            "seek missed the exact sample"
        );
    }

    #[test]
    fn alac_is_lossless_at_its_own_depth() {
        for (bits, fmt) in [(16, "s16p"), (24, "s32p")] {
            let samples = noise(2 * 44_100 * 2, bits);
            let (wav, m4a) = (temp(&format!("l{bits}.wav")), temp(&format!("l{bits}.m4a")));
            write_wav(&wav, &samples, 44_100, 2, bits as u16);
            if !convert(&wav, &m4a, &["-c:a", "alac", "-sample_fmt", fmt]) {
                return;
            }
            let (got, format) = decode_all(&m4a, 0.0);
            assert_eq!(format.bits, Some(bits), "ALAC was taken for a lossy file");
            assert!(got == samples, "{bits}-bit ALAC changed while decoding");
        }
        assert_eq!(alac_bits(&[0, 0, 4, 0, 0, 24, 0, 0]), Some(24));
        assert_eq!(alac_bits(&[]), None);
    }

    #[test]
    fn aac_begins_and_ends_with_the_music() {
        let samples = tone(3 * 44_100, 30_000);
        let (wav, m4a) = (temp("c.wav"), temp("c.m4a"));
        write_wav(&wav, &samples, 44_100, 2, 16);
        if !convert(&wav, &m4a, &["-c:a", "aac", "-b:a", "256k"]) {
            return;
        }
        let (got, format) = decode_all(&m4a, 0.0);
        assert_eq!(format.bits, None);
        assert_eq!(
            got.len(),
            samples.len(),
            "encoder delay or padding was played"
        );
        assert!(onset(&got).abs_diff(30_000) < 8, "{}", onset(&got));
        let (tail, _) = decode_all(&m4a, 0.5);
        assert_eq!(tail.len(), samples.len() - 2 * 22_050);
        assert!(onset(&tail).abs_diff(30_000 - 22_050) < 8);

        // What iTunes writes comes first.
        let mut tag = lofty::mp4::Ilst::new();
        tag.insert(lofty::mp4::Atom::new(
            lofty::mp4::AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "iTunSMPB".into(),
            },
            lofty::mp4::AtomData::UTF8(format!(
                " 00000000 {:08X} 00000000 {:016X}",
                1024 + 441,
                3 * 44_100 - 1000
            )),
        ));
        lofty::tag::TagExt::save_to_path(&tag, &m4a, Default::default()).unwrap();
        let (got, _) = decode_all(&m4a, 0.0);
        assert_eq!(got.len(), 2 * (3 * 44_100 - 1000));
        assert!(onset(&got).abs_diff(30_000 - 441) < 8);
    }

    #[test]
    fn vorbis_has_its_length_and_seeks() {
        let samples = tone(3 * 44_100, 30_000);
        let (wav, ogg) = (temp("v.wav"), temp("v.ogg"));
        write_wav(&wav, &samples, 44_100, 2, 16);
        if !convert(&wav, &ogg, &["-c:a", "libvorbis", "-q:a", "6"]) {
            return;
        }
        let (got, format) = decode_all(&ogg, 0.0);
        assert_eq!(format.bits, None);
        assert_eq!(got.len(), samples.len());
        assert!(onset(&got).abs_diff(30_000) < 8, "{}", onset(&got));
        let (tail, _) = decode_all(&ogg, 0.5);
        assert_eq!(tail.len(), samples.len() - 2 * 22_050);
        assert!(
            onset(&tail).abs_diff(30_000 - 22_050) < 8,
            "{}",
            onset(&tail)
        );
    }

    #[test]
    fn a_start_after_the_end_is_just_the_end() {
        let samples = noise(2 * 44_100, 16);
        let wav = temp("short.wav");
        write_wav(&wav, &samples, 44_100, 2, 16);
        let mut paths = vec![wav.clone()];
        let flac = temp("short.flac");
        let mp3 = temp("short.mp3");
        if convert(&wav, &flac, &[]) && convert(&wav, &mp3, &[]) {
            paths.extend([flac, mp3]);
        }
        for path in paths {
            let (got, _) = decode_from(&mut open(&path, 60.0));
            assert!(got.is_empty(), "{path:?}");
        }
    }
}
