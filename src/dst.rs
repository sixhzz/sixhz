//! DST, the lossless compression of DSD that most SACDs use (ISO/IEC 14496-3, part 10), and how
//! sound kept in frames is read as if it were one run of plain DSD.
//!
//! The decoder follows the standard the way FFmpeg's `dstdec.c` (LGPL 2.1 or later) does.

use anyhow::{Result, bail};
use std::io::{self, Read, Seek, SeekFrom};
use symphonia::core::io::MediaSource;

/// Frames a second, as on a CD.
pub const FRAMES: u32 = 75;
const CHANNELS: usize = 6;
const SETS: usize = 2 * CHANNELS;
const SILENCE: u8 = 0x69;

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// Zeros after the end, as the standard wants.
    fn bit(&mut self) -> u32 {
        let byte = self.data.get(self.at / 8).copied().unwrap_or(0);
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        u32::from(bit)
    }

    fn take(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit())
    }

    fn signed(&mut self, n: u32) -> i32 {
        let shift = 32 - n;
        (self.take(n) << shift) as i32 >> shift
    }

    fn over(&self) -> bool {
        self.at > self.data.len() * 8
    }

    /// A signed Golomb code.
    fn golomb(&mut self, k: u32) -> Result<i32> {
        let mut high = 0;
        while self.bit() == 0 {
            high += 1;
            if self.over() || high > 1 << 16 {
                bail!("quadro DST danificado");
            }
        }
        let v = (high << k | self.take(k)) as i32;
        Ok(if v != 0 && self.bit() == 1 { -v } else { v })
    }
}

/// The prediction filters, or the tables of probabilities.
struct Table {
    sets: usize,
    length: [usize; SETS],
    coeff: [[i32; 128]; SETS],
}

struct Kind {
    predict: [[i32; 3]; 3],
    length_bits: u32,
    bits: u32,
    signed: bool,
    offset: i32,
}

const FILTERS: Kind = Kind {
    predict: [[-8, 0, 0], [-16, 8, 0], [-9, -5, 6]],
    length_bits: 7,
    bits: 9,
    signed: true,
    offset: 0,
};
const CHANCES: Kind = Kind {
    predict: [[-8, 0, 0], [-16, 8, 0], [-24, 24, -8]],
    length_bits: 6,
    bits: 7,
    signed: false,
    offset: 1,
};

impl Table {
    fn new(sets: usize) -> Table {
        Table {
            sets,
            length: [0; SETS],
            coeff: [[0; 128]; SETS],
        }
    }

    fn read(&mut self, bits: &mut Bits, kind: &Kind) -> Result<()> {
        for set in 0..self.sets {
            let length = bits.take(kind.length_bits) as usize + 1;
            self.length[set] = length;
            let coeff = &mut self.coeff[set];
            let plain = |bits: &mut Bits| match kind.signed {
                true => bits.signed(kind.bits) + kind.offset,
                false => bits.take(kind.bits) as i32 + kind.offset,
            };
            if bits.bit() == 0 {
                for c in &mut coeff[..length] {
                    *c = plain(bits);
                }
                continue;
            }
            let method = bits.take(2) as usize;
            if method == 3 {
                bail!("quadro DST danificado");
            }
            for c in &mut coeff[..=method] {
                *c = plain(bits);
            }
            let k = bits.take(3);
            for j in method + 1..length {
                let x: i32 = (0..=method)
                    .map(|i| kind.predict[method][i].wrapping_mul(coeff[j - i - 1]))
                    .fold(0, i32::wrapping_add);
                let mut c = bits.golomb(k)?;
                c -= if x >= 0 { (x + 4) / 8 } else { -((-x + 3) / 8) };
                let range = match kind.signed {
                    true => -(1 << (kind.bits - 1))..1 << (kind.bits - 1),
                    false => kind.offset..kind.offset + (1 << kind.bits),
                };
                if !range.contains(&c) {
                    bail!("quadro DST danificado");
                }
                coeff[j] = c;
            }
        }
        Ok(())
    }
}

/// Which set each channel uses, and how many there are.
fn read_map(bits: &mut Bits, channels: usize) -> Result<([usize; CHANNELS], usize)> {
    let (mut map, mut sets) = ([0; CHANNELS], 1usize);
    if bits.bit() == 1 {
        return Ok((map, sets));
    }
    for to in &mut map[1..channels] {
        *to = bits.take(sets.ilog2() + 1) as usize;
        if *to > sets {
            bail!("quadro DST danificado");
        }
        sets += usize::from(*to == sets);
    }
    Ok((map, sets))
}

/// The arithmetic decoder, with 12 bits.
struct Coder {
    a: u32,
    c: u32,
}

impl Coder {
    #[inline]
    fn next(&mut self, bits: &mut Bits, chance: u32) -> u32 {
        let k = self.a >> 8 | (self.a >> 7 & 1);
        let q = k * chance;
        let rest = self.a - q;
        let one = self.c < rest;
        if one {
            self.a = rest;
        } else {
            self.a = q;
            self.c -= rest;
        }
        if self.a < 2048 {
            let n = 11 - self.a.max(1).ilog2();
            self.a <<= n;
            self.c = self.c << n | bits.take(n);
        }
        u32::from(one)
    }
}

/// One frame, as plain DSD with a byte of each channel in turn. `size` is that of a plain frame.
pub fn decode(frame: &[u8], channels: usize, size: usize, out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    if frame.len() < 2 || !(1..=CHANNELS).contains(&channels) {
        bail!("quadro DST danificado");
    }
    let mut bits = Bits { data: frame, at: 0 };
    if bits.bit() == 0 {
        // Sound that did not get smaller is kept as it is.
        out.extend_from_slice(&frame[1..frame.len().min(size + 1)]);
        out.resize(size, SILENCE);
        return Ok(());
    }
    if bits.take(3) != 0b111 {
        bail!("o DST deste disco usa uma segmentação que o sixhz não lê");
    }
    let same = bits.bit() == 1;
    let (filter_of, sets) = read_map(&mut bits, channels)?;
    let (chance_of, chance_sets) = match same {
        true => (filter_of, sets),
        false => read_map(&mut bits, channels)?,
    };
    let half: [bool; CHANNELS] =
        std::array::from_fn(|c| if c < channels { bits.bit() == 1 } else { false });
    let mut filters = Table::new(sets);
    filters.read(&mut bits, &FILTERS)?;
    let mut chances = Table::new(chance_sets);
    chances.read(&mut bits, &CHANCES)?;
    if bits.bit() != 0 {
        bail!("quadro DST danificado");
    }

    // What each byte of the last 128 bits adds to the prediction.
    let mut sums = vec![[[0i16; 256]; 16]; sets];
    for (set, sums) in sums.iter_mut().enumerate() {
        let coeff = &filters.coeff[set][..filters.length[set]];
        for (byte, part) in coeff.chunks(8).enumerate() {
            for (value, sum) in sums[byte].iter_mut().enumerate() {
                *sum = (part.iter().enumerate())
                    .map(|(i, c)| if value >> i & 1 == 1 { *c } else { -c } as i16)
                    .sum();
            }
        }
    }

    let mut coder = Coder {
        a: 4095,
        c: bits.take(12),
    };
    let first = (filters.coeff[0][0] & 127) as u8;
    coder.next(&mut bits, u32::from(first.reverse_bits() >> 1) + 1);
    let mut past = [[0xAAu8; 16]; CHANNELS].map(u128::from_le_bytes);
    out.resize(size, 0);
    for i in 0..size / channels * 8 {
        for c in 0..channels {
            let set = filter_of[c];
            let bytes = past[c].to_le_bytes();
            let predict = (sums[set].iter().zip(bytes))
                .fold(0i16, |sum, (t, b)| sum.wrapping_add(t[usize::from(b)]));
            let chance = if !half[c] || i >= filters.length[set] {
                let table = chance_of[c];
                let index = usize::from(predict.unsigned_abs() >> 3);
                chances.coeff[table][index.min(chances.length[table] - 1)] as u32
            } else {
                128
            };
            let wrong = coder.next(&mut bits, chance);
            let bit = u32::from(predict < 0) ^ wrong;
            out[i / 8 * channels + c] |= (bit as u8) << (7 - i % 8);
            past[c] = past[c] << 1 | u128::from(bit);
        }
    }
    Ok(())
}

/// Sound kept in frames of one 75th of a second.
pub trait Frames: Send + Sync {
    /// Frame `n` as it is in the file. Empty when it is missing.
    fn frame(&mut self, n: u64, out: &mut Vec<u8>) -> io::Result<()>;
    /// Whether the last one is in DST.
    fn is_packed(&self) -> bool;
}

/// Frames as one run of plain DSD, with a byte of each channel in turn.
pub struct Plain<F> {
    frames: F,
    channels: usize,
    /// Bytes of each frame, and all of them.
    size: usize,
    length: u64,
    at: u64,
    raw: Vec<u8>,
    held: Vec<u8>,
    which: Option<u64>,
}

impl<F: Frames> Plain<F> {
    pub fn new(frames: F, channels: usize, rate: u32, count: u64) -> Plain<F> {
        let size = (rate / 8 / FRAMES) as usize * channels;
        Plain {
            frames,
            channels,
            size,
            length: count * size as u64,
            at: 0,
            raw: Vec::new(),
            held: Vec::new(),
            which: None,
        }
    }
}

impl<F: Frames> Read for Plain<F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.length || out.is_empty() {
            return Ok(0);
        }
        let n = self.at / self.size as u64;
        if self.which != Some(n) {
            self.which = None;
            self.frames.frame(n, &mut self.raw)?;
            let whole = match self.frames.is_packed() {
                true => decode(&self.raw, self.channels, self.size, &mut self.held).is_ok(),
                false => {
                    std::mem::swap(&mut self.raw, &mut self.held);
                    self.held.len() == self.size
                }
            };
            // A damaged frame is silent, as on a player.
            if !whole {
                self.held.clear();
                self.held.resize(self.size, SILENCE);
            }
            self.which = Some(n);
        }
        let from = (self.at % self.size as u64) as usize;
        let many = out.len().min(self.size - from);
        out[..many].copy_from_slice(&self.held[from..from + many]);
        self.at += many as u64;
        Ok(many)
    }
}

impl<F> Seek for Plain<F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.length.checked_add_signed(d),
            SeekFrom::Current(d) => self.at.checked_add_signed(d),
        };
        self.at = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl<F: Frames> MediaSource for Plain<F> {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

/// The frames of a DFF file in DST.
pub struct Dff {
    stream: Box<dyn MediaSource>,
    /// Where each frame is, and its size.
    places: Vec<(u64, u32)>,
}

impl Dff {
    /// `start` and `end` are those of the inside of the chunk with the frames.
    pub fn open(mut stream: Box<dyn MediaSource>, start: u64, end: u64) -> io::Result<Dff> {
        let mut places = Vec::new();
        let mut at = start;
        let mut head = [0; 12];
        while at + 12 <= end {
            stream.seek(SeekFrom::Start(at))?;
            if stream.read_exact(&mut head).is_err() {
                break;
            }
            let long = u64::from_be_bytes([
                head[4], head[5], head[6], head[7], head[8], head[9], head[10], head[11],
            ]);
            if &head[..4] == b"DSTF"
                && let Ok(size) = u32::try_from(long)
            {
                places.push((at + 12, size));
            }
            let Some(next) = (at + 12).checked_add(long).map(|n| n + long % 2) else {
                break;
            };
            at = next;
        }
        Ok(Dff { stream, places })
    }

    pub fn count(&self) -> u64 {
        self.places.len() as u64
    }
}

impl Frames for Dff {
    fn frame(&mut self, n: u64, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        let Some(&(at, size)) = self.places.get(n as usize) else {
            return Ok(());
        };
        self.stream.seek(SeekFrom::Start(at))?;
        // No frame in DST is larger than one that is not.
        (&mut self.stream)
            .take(u64::from(size).min(1 << 20))
            .read_to_end(out)?;
        Ok(())
    }

    fn is_packed(&self) -> bool {
        true
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::decode::tests::{ffmpeg, temp};
    use crate::dsd::tests::{files, tone};
    use crate::dsd::{Reader, Way};

    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(&mut self, value: u32, n: u32) {
            self.bits.extend((0..n).rev().map(|i| value >> i & 1 == 1));
        }

        fn bytes(&self) -> Vec<u8> {
            let byte =
                |c: &[bool]| (0..8).fold(0, |v, i| v << 1 | u8::from(c.get(i) == Some(&true)));
            self.bits.chunks(8).map(byte).collect()
        }
    }

    /// The other way around of [`Coder`].
    struct Encoder {
        a: u32,
        low: u32,
        out: Vec<bool>,
    }

    impl Encoder {
        fn carry(&mut self) {
            for b in self.out.iter_mut().rev() {
                *b = !*b;
                if *b {
                    return;
                }
            }
        }

        fn add(&mut self, one: bool, chance: u32) {
            let k = self.a >> 8 | (self.a >> 7 & 1);
            let q = k * chance;
            let rest = self.a - q;
            if one {
                self.a = rest;
            } else {
                self.a = q;
                self.low += rest;
                if self.low > 4095 {
                    self.low &= 4095;
                    self.carry();
                }
            }
            while self.a < 2048 {
                self.a <<= 1;
                self.out.push(self.low & 2048 != 0);
                self.low = self.low << 1 & 4095;
            }
        }

        fn end(mut self) -> Vec<bool> {
            self.out
                .extend((0..12).rev().map(|i| self.low >> i & 1 == 1));
            self.out
        }
    }

    /// One frame in DST, with a filter for each channel and one of the sets in Golomb codes.
    pub fn encode(plain: &[u8], channels: usize) -> Vec<u8> {
        let filters: [&[i32]; 2] = [&[-60, -10, 25, -12, 6, 3, -2, 1, 1], &[-90, -20, 20]];
        let chances: &[i32] = &[128, 120, 112, 104, 96, 88, 80, 72, 64, 56, 48, 40];
        let mut w = Writer::default();
        // In DST, all with the same segments, and one set of chances for all.
        w.put(0b1111, 4);
        w.put(0, 1);
        w.put(0, 1);
        for c in 1..channels {
            w.put((c % 2) as u32, if c == 1 { 1 } else { 2 });
        }
        w.put(1, 1);
        for c in 0..channels {
            w.put(u32::from(c == 0), 1);
        }
        let sets = channels.min(2);
        for (i, f) in filters[..sets].iter().enumerate() {
            w.put(f.len() as u32 - 1, 7);
            w.put(i as u32, 1);
            if i == 0 {
                for c in *f {
                    w.put(*c as u32 & 511, 9);
                }
                continue;
            }
            // Method 0: the first as it is, the others from the one before.
            w.put(0, 2);
            w.put(f[0] as u32 & 511, 9);
            w.put(3, 3);
            for j in 1..f.len() {
                let x = -8 * f[j - 1];
                let rest = f[j] + if x >= 0 { (x + 4) / 8 } else { -((-x + 3) / 8) };
                let v = rest.unsigned_abs();
                w.put(1, (v >> 3) + 1);
                w.put(v & 7, 3);
                if v != 0 {
                    w.put(u32::from(rest < 0), 1);
                }
            }
        }
        w.put(chances.len() as u32 - 1, 6);
        w.put(0, 1);
        for c in chances {
            w.put(*c as u32 - 1, 7);
        }
        w.put(0, 1);
        let mut coder = Encoder {
            a: 4095,
            low: 0,
            out: Vec::new(),
        };
        let first = (filters[0][0] & 127) as u8;
        coder.add(false, u32::from(first.reverse_bits() >> 1) + 1);
        let mut past = vec![u128::from_le_bytes([0xAA; 16]); channels];
        for i in 0..plain.len() / channels * 8 {
            for c in 0..channels {
                let f = filters[c % 2 % sets];
                let predict: i32 = (f.iter().enumerate())
                    .map(|(j, k)| if past[c] >> j & 1 == 1 { *k } else { -k })
                    .sum();
                let index = (predict.unsigned_abs() >> 3) as usize;
                let chance = match c == 0 && i < f.len() {
                    true => 128,
                    false => chances[index.min(chances.len() - 1)] as u32,
                };
                let bit = plain[i / 8 * channels + c] >> (7 - i % 8) & 1 == 1;
                coder.add(bit != (predict < 0), chance);
                past[c] = past[c] << 1 | u128::from(bit);
            }
        }
        w.bits.extend(coder.end());
        w.bytes()
    }

    fn chunk(name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut all = name.to_vec();
        all.extend((data.len() as u64).to_be_bytes());
        all.extend(data);
        all.resize(all.len() + data.len() % 2, 0);
        all
    }

    /// A DFF file in DST out of plain DSD, with a byte of each channel in turn.
    fn dff(plain: &[u8], channels: usize, whole: Option<usize>) -> Vec<u8> {
        let mut about = b"SND ".to_vec();
        about.extend(chunk(b"FS  ", &2_822_400u32.to_be_bytes()));
        let mut names = (channels as u16).to_be_bytes().to_vec();
        names.extend([*b"SLFT", *b"SRGT"].concat());
        about.extend(chunk(b"CHNL", &names));
        about.extend(chunk(b"CMPR", b"DST \x0bDST Encoded"));
        let frames: Vec<_> = plain.chunks_exact(4704 * channels).collect();
        let mut info = (frames.len() as u32).to_be_bytes().to_vec();
        info.extend(75u16.to_be_bytes());
        let mut sound = chunk(b"FRTE", &info);
        for (i, f) in frames.iter().enumerate() {
            // One of them may be as it is, which the format allows.
            let coded = match whole == Some(i) {
                true => [&[0][..], f].concat(),
                false => encode(f, channels),
            };
            sound.extend(chunk(b"DSTF", &coded));
        }
        let mut form = b"DSD ".to_vec();
        form.extend(chunk(b"FVER", &[1, 5, 0, 0]));
        form.extend(chunk(b"PROP", &about));
        form.extend(chunk(b"DST ", &sound));
        chunk(b"FRM8", &form)
    }

    fn pcm(path: &std::path::Path, seconds: f64) -> Vec<i32> {
        let file = Box::new(std::fs::File::open(path).unwrap());
        let mut reader = Reader::open(file, seconds, Way::Pcm).unwrap();
        let mut out = Vec::new();
        while reader.next(|s| out.push(s)).unwrap().is_some() {}
        out
    }

    #[test]
    fn what_is_compressed_comes_back_bit_for_bit() {
        let [a, b] = [440.0, 1500.0].map(|hz| tone(2_822_400, 0.2, hz, 0.4));
        let a = &a[..4704 * 15];
        let b = &b[..4704 * 15];
        let plain: Vec<u8> = a.iter().zip(b).flat_map(|(a, b)| [*a, *b]).collect();
        let mut back = Vec::new();
        for (i, frame) in plain.as_chunks::<9408>().0.iter().enumerate() {
            let coded = encode(frame, 2);
            decode(&coded, 2, 9408, &mut back).unwrap();
            assert!(back == frame);
            if i > 0 {
                continue;
            }
            // Damage is an error or other bits, never a panic.
            for at in 0..40 {
                let mut bad = coded.clone();
                bad[at] ^= 0x55;
                let _ = decode(&bad, 2, 9408, &mut back);
                let _ = decode(&coded[..at], 2, 9408, &mut back);
            }
        }
        let packed = temp("packed.dff");
        std::fs::write(&packed, dff(&plain, 2, Some(3))).unwrap();
        let [_, open] = files("unpacked", 2_822_400, &[a.to_vec(), b.to_vec()], "x");
        assert!(pcm(&packed, 0.0) == pcm(&open, 0.0));
        assert!(pcm(&packed, 0.1) == pcm(&open, 0.1));
        // FFmpeg, which is right about real discs, must read the same in both. It does not read
        // the frames that are not compressed.
        std::fs::write(&packed, dff(&plain, 2, None)).unwrap();
        let read = |from: &std::path::Path, name: &str| {
            let out = temp(name);
            let (from, to) = (from.to_str().unwrap(), out.to_str().unwrap());
            ffmpeg(&["-i", from, "-f", "f32le", to]).then(|| std::fs::read(&out).unwrap())
        };
        if let Some(theirs) = read(&packed, "packed.raw") {
            assert!(theirs == read(&open, "open.raw").unwrap());
        }
    }

    #[test]
    #[ignore = "a measure of speed, for a release build"]
    fn how_fast_it_is() {
        let a = tone(2_822_400, 1.0, 440.0, 0.4);
        let plain: Vec<u8> = a.iter().flat_map(|a| [*a, *a]).collect();
        let frames: Vec<_> = (plain.as_chunks::<9408>().0.iter())
            .map(|f| encode(f, 2))
            .collect();
        let start = std::time::Instant::now();
        let mut out = Vec::new();
        for f in &frames {
            decode(f, 2, 9408, &mut out).unwrap();
        }
        println!("{} frames in {:?}", frames.len(), start.elapsed());
    }
}
