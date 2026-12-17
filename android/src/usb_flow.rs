//! The sound on its way to a DAC driven directly: how many samples go in each packet, following what
//! the DAC says it wants, and the queue that keeps the sound going while the phone sleeps.

use super::desc::{Endpoint, Speed};
use super::{Dac, Transfer, Trouble};
use crate::output::Port;
use anyhow::Result;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

/// Sound kept with the kernel, in milliseconds: enough for a phone with the screen off, little
/// enough for the volume to follow at once.
const QUEUE: u32 = 160;
/// Below this the queue is filled with silence rather than left to run dry.
const LOW: u32 = 40;
/// Silence before the first sound: many DACs wake up slowly and would eat the first note.
const LEAD: u32 = 80;
/// Silence after the last one, for what the DAC itself still holds.
const TAIL: u32 = 20;
/// One transfer, in milliseconds.
const PART: u32 = 10;
/// Feedback transfers kept with the kernel.
const EARS: usize = 8;
/// Between looks for more audio while there is none.
const DRY: Duration = Duration::from_millis(5);
/// Transfers in a row of which nothing arrived, before the DAC is given up.
const DEAF: u32 = 50;

/// Says how many frames go in each packet, so that they average to the rate.
pub struct Pacer {
    nominal: u64,
    /// Frames a second, with 16 bits after the point, and the packets a second likewise.
    rate: u64,
    packets: u64,
    left: u64,
    /// What fits in a packet.
    most: u32,
}

impl Pacer {
    /// A clock further off than this is not believed. Together with [`QUEUE`], which is how late
    /// the DAC hears us answer, it bounds how far its own small buffer can stray: under 1 ms.
    const ASTRAY: u64 = 200;
    /// How slowly the feedback is followed: it jumps up and down around the real rate.
    const CALM: i64 = 16;

    pub fn new(rate: u32, speed: Speed, shift: u32, most: u32) -> Pacer {
        let nominal = u64::from(rate) << 16;
        Pacer {
            nominal,
            rate: nominal,
            packets: (u64::from(speed.ticks()) << 16) >> shift,
            left: 0,
            most,
        }
    }

    /// True when packets of `most` frames can carry `rate`.
    pub fn fits(rate: u32, speed: Speed, shift: u32, most: u32) -> bool {
        (u64::from(rate) << shift).div_ceil(speed.ticks().into()) <= most.into()
    }

    pub fn next(&mut self) -> u32 {
        self.left += self.rate;
        let frames = self.left / self.packets;
        self.left %= self.packets;
        (frames as u32).min(self.most)
    }

    /// Goes towards `rate`, as the DAC asked.
    fn follow(&mut self, rate: u64) {
        let edge = self.nominal / Pacer::ASTRAY;
        let rate = rate.clamp(self.nominal - edge, self.nominal + edge);
        let step = (rate as i64 - self.rate as i64) / Pacer::CALM;
        self.rate = self.rate.saturating_add_signed(step);
    }

    /// Frames a second.
    #[cfg(test)]
    pub fn rate(&self) -> f64 {
        self.rate as f64 / 65_536.0
    }
}

/// Reads what an asynchronous DAC asks for. The class 1 says frames per millisecond with 14 bits
/// after the point, and the class 2 frames per microframe with 16, but enough DACs mix them up, or
/// count by another interval, that the place of the point is found by what makes sense.
pub struct Ear {
    ticks: u32,
    /// Places to move the point by, once known.
    shift: Option<i32>,
}

impl Ear {
    pub fn new(speed: Speed) -> Ear {
        Ear {
            ticks: speed.ticks(),
            shift: None,
        }
    }

    /// Frames a second with 16 bits after the point, or nothing when it makes no sense.
    pub fn hear(&mut self, packet: &[u8], nominal: u64) -> Option<u64> {
        let value = match *packet {
            [a, b, c] => u32::from_le_bytes([a, b, c, 0]),
            [a, b, c, d, ..] => u32::from_le_bytes([a, b, c, d]) & 0x0FFF_FFFF,
            _ => return None,
        };
        if value == 0 {
            return None;
        }
        let said = u64::from(value) * u64::from(self.ticks);
        let moved = |shift: i32| match shift {
            0.. => said << shift,
            _ => said >> -shift,
        };
        let near = |rate: u64| rate >= nominal - nominal / 8 && rate <= nominal + nominal / 8;
        if let Some(rate) = self.shift.map(moved).filter(|&r| near(r)) {
            return Some(rate);
        }
        // From 16.16 for a whole millisecond at high speed to 10.14 with a few bits to spare.
        self.shift = (-6..=6).find(|&s| near(moved(s)));
        self.shift.map(moved)
    }
}

/// What a stream needs to know of the way it goes.
pub struct Way {
    pub data: Endpoint,
    pub feedback: Option<Endpoint>,
    pub speed: Speed,
    pub rate: u32,
    pub frame_bytes: usize,
    /// Two frames without sound: zeros, or for DSD the pattern that means it.
    pub silence: Vec<u8>,
}

impl Way {
    /// Makes `out` `size` bytes long with silence. What is there is whole frames.
    fn fill(&self, out: &mut Vec<u8>, size: usize) {
        let missing = size.saturating_sub(out.len());
        out.extend(self.silence.iter().cycle().take(missing));
    }
}

struct Flow {
    pacer: Pacer,
    ear: Option<Ear>,
    /// Sound not handed over yet, and how much of it is already gone.
    fifo: Vec<u8>,
    gone: usize,
    /// The frames in each packet of the next transfer.
    next: Vec<u32>,
    /// The frames of each transfer the kernel has, the oldest first, and their sum.
    flying: VecDeque<usize>,
    flown: usize,
    /// Frames the DAC was done with since the start.
    played: u64,
    ears: usize,
    /// Buffers to use again.
    spare: Vec<Transfer>,
    started: bool,
    /// The engine had less than there was room for.
    short: bool,
    offered: usize,
    /// Transfers in a row that did not arrive.
    deaf: u32,
    broken: Option<anyhow::Error>,
}

/// A stream to the DAC, as the engine sees any other.
pub struct Wire {
    dac: Rc<Dac>,
    way: Way,
    /// Packets in one transfer of sound and of feedback.
    packets: usize,
    ear_packets: usize,
    flow: RefCell<Flow>,
}

impl Wire {
    pub fn new(dac: Rc<Dac>, way: Way) -> Wire {
        let most = way.data.capacity(way.speed) / way.frame_bytes as u32;
        let in_part = |e: &Endpoint| ((way.speed.ticks() * PART / 1000) >> e.shift()).max(1);
        let packets = in_part(&way.data) as usize;
        let ear_packets = way.feedback.as_ref().map_or(0, in_part) as usize;
        let mut fifo = Vec::new();
        way.fill(&mut fifo, frames(way.rate, LEAD) * way.frame_bytes);
        let flow = Flow {
            pacer: Pacer::new(way.rate, way.speed, way.data.shift(), most),
            ear: way.feedback.map(|_| Ear::new(way.speed)),
            fifo,
            gone: 0,
            next: Vec::new(),
            flying: VecDeque::new(),
            flown: 0,
            played: 0,
            ears: 0,
            spare: Vec::new(),
            started: false,
            short: false,
            offered: 0,
            deaf: 0,
            broken: None,
        };
        Wire {
            dac,
            way,
            packets,
            ear_packets,
            flow: RefCell::new(flow),
        }
    }

    fn frames(&self, ms: u32) -> usize {
        frames(self.way.rate, ms)
    }

    fn waiting(&self, f: &Flow) -> usize {
        (f.fifo.len() - f.gone) / self.way.frame_bytes
    }

    fn room(&self, f: &Flow) -> usize {
        self.frames(QUEUE).saturating_sub(self.waiting(f) + f.flown)
    }

    /// Takes back what the DAC is done with and hands over what waits.
    fn turn(&self, f: &mut Flow) -> Result<()> {
        if !f.started {
            return Ok(());
        }
        while let Some(done) = self.dac.usb.reap().map_err(|e| self.dac.trouble(e))? {
            if done.endpoint == self.way.data.address {
                let frames = f.flying.pop_front().unwrap_or(0);
                f.flown -= frames;
                f.played += frames as u64;
                let arrived = done.packets.iter().any(|p| p.status == 0);
                f.deaf = if arrived { 0 } else { f.deaf + 1 };
                f.spare.push(done);
                if f.deaf >= DEAF {
                    return Err(Trouble::Stuck.into());
                }
            } else {
                f.ears = f.ears.saturating_sub(1);
                self.listen(f, &done);
                self.hang_on(f, Some(done))?;
            }
        }
        self.pass(f)
    }

    fn listen(&self, f: &mut Flow, done: &Transfer) {
        let Some(ear) = &mut f.ear else {
            return;
        };
        let mut at = 0;
        for p in &done.packets {
            let got = done.data.get(at..at + p.length.min(p.actual) as usize);
            at += p.length as usize;
            if p.status == 0
                && let Some(rate) = got.and_then(|got| ear.hear(got, f.pacer.nominal))
            {
                f.pacer.follow(rate);
            }
        }
    }

    /// Sends a request for feedback. A DAC that refuses it plays at the plain rate.
    fn hang_on(&self, f: &mut Flow, used: Option<Transfer>) -> Result<()> {
        let Some(from) = self.way.feedback else {
            return Ok(());
        };
        let size = from.capacity(self.way.speed).min(64);
        let mut t = used.unwrap_or_default();
        t.prepare(from.address, (0..self.ear_packets).map(|_| size));
        t.data.clear();
        t.data.resize(size as usize * self.ear_packets, 0);
        match self.dac.usb.submit(t) {
            Ok(()) => f.ears += 1,
            Err(e) => match self.dac.trouble(e) {
                Trouble::Gone => return Err(Trouble::Gone.into()),
                other => {
                    crate::log::write(&format!("the DAC gives no feedback: {other:?}"));
                    f.ear = None;
                }
            },
        }
        Ok(())
    }

    /// Hands over whole transfers while there is sound for them, and silence when the queue is
    /// about to run dry.
    fn pass(&self, f: &mut Flow) -> Result<()> {
        loop {
            if f.next.is_empty() {
                f.next = (0..self.packets).map(|_| f.pacer.next()).collect();
            }
            let frames = f.next.iter().sum::<u32>() as usize;
            let bytes = frames * self.way.frame_bytes;
            if f.fifo.len() - f.gone < bytes {
                if f.flown >= self.frames(LOW) {
                    break;
                }
                self.way.fill(&mut f.fifo, f.gone + bytes);
            }
            let mut t = f.spare.pop().unwrap_or_default();
            let size = self.way.frame_bytes as u32;
            t.prepare(self.way.data.address, f.next.drain(..).map(|n| n * size));
            t.data.clear();
            t.data.extend_from_slice(&f.fifo[f.gone..f.gone + bytes]);
            f.gone += bytes;
            (self.dac.usb.submit(t)).map_err(|e| self.dac.trouble(e))?;
            f.flying.push_back(frames);
            f.flown += frames;
        }
        f.fifo.drain(..f.gone);
        f.gone = 0;
        Ok(())
    }

    /// Waits until the DAC has played all that was handed over, and a little silence.
    fn play_out(&self, f: &mut Flow) -> Result<()> {
        let usb = &self.dac.usb;
        let last = f.played + (f.flown + self.waiting(f) + self.frames(TAIL)) as u64;
        let end = usb.now() + Duration::from_millis((2 * QUEUE).into());
        loop {
            // It goes on with silence by itself.
            self.turn(f)?;
            if f.played >= last || usb.now() >= end {
                return Ok(());
            }
            usb.sleep(DRY);
        }
    }
}
fn frames(rate: u32, ms: u32) -> usize {
    (u64::from(rate) * u64::from(ms) / 1000) as usize
}

impl Port for Wire {
    /// Sleeps until a quarter of the queue is free. What goes wrong is said by `space`, which
    /// comes next.
    fn wait(&self, ms: u32) -> bool {
        let mut f = self.flow.borrow_mut();
        let usb = &self.dac.usb;
        let end = usb.now() + Duration::from_millis(ms.into());
        if std::mem::take(&mut f.short) {
            usb.sleep(DRY);
        }
        loop {
            if let Err(e) = self.turn(&mut f) {
                f.broken = Some(e);
                return true;
            }
            let (room, quarter) = (self.room(&f), self.frames(QUEUE / 4));
            if room >= quarter {
                return true;
            }
            let now = usb.now();
            if now >= end {
                f.broken = Some(Trouble::Stuck.into());
                return true;
            }
            let missing = (quarter - room) as u64 * 1000 / u64::from(self.way.rate.max(1));
            usb.sleep(Duration::from_millis(missing.max(2)).min(end - now));
        }
    }

    fn space(&self) -> Result<usize> {
        let mut f = self.flow.borrow_mut();
        if let Some(e) = f.broken.take() {
            return Err(e);
        }
        self.turn(&mut f)?;
        f.offered = self.room(&f);
        f.short = f.offered > 0;
        Ok(f.offered)
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut f = self.flow.borrow_mut();
        f.short = bytes.len() / self.way.frame_bytes < f.offered;
        f.fifo.extend_from_slice(bytes);
        self.turn(&mut f)
    }

    fn patient(&self) -> bool {
        true
    }

    fn pending(&self) -> u64 {
        let f = self.flow.borrow();
        (self.waiting(&f) + f.flown) as u64
    }

    fn start(&self) -> Result<()> {
        let mut f = self.flow.borrow_mut();
        f.started = true;
        while f.ear.is_some() && f.ears < EARS {
            self.hang_on(&mut f, None)?;
        }
        self.turn(&mut f)
    }

    fn drain(&self) {
        let mut f = self.flow.borrow_mut();
        if f.started
            && let Err(e) = self.play_out(&mut f)
        {
            crate::log::write(&format!("the end did not reach the DAC: {e:#}"));
        }
    }

    fn stop(&self) {
        let mut f = self.flow.borrow_mut();
        self.dac.usb.cancel();
        f.flying.clear();
        f.flown = 0;
        f.ears = 0;
        f.fifo.clear();
        f.gone = 0;
        f.started = false;
        f.short = false;
        f.deaf = 0;
        f.broken = None;
    }
}

/// Whatever way the stream ends, nothing of it stays with the kernel.
impl Drop for Wire {
    fn drop(&mut self) {
        self.dac.usb.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packets_average_to_the_rate_exactly() {
        for (rate, speed, shift, wanted) in [
            (44_100, Speed::Full, 0, [44, 45]),
            (44_100, Speed::High, 0, [5, 6]),
            (44_100, Speed::High, 3, [44, 45]),
            (48_000, Speed::High, 0, [6, 6]),
            (176_400, Speed::Super, 0, [22, 23]),
            (352_800, Speed::High, 0, [44, 45]),
        ] {
            let mut p = Pacer::new(rate, speed, shift, 1000);
            let each: Vec<u32> = (0..speed.ticks() >> shift).map(|_| p.next()).collect();
            assert_eq!(each.iter().sum::<u32>(), rate, "{rate} at {speed:?}");
            assert!(each.iter().all(|n| wanted.contains(n)), "{rate}: {each:?}");
        }
    }

    #[test]
    fn a_packet_never_grows_past_what_fits() {
        assert!(Pacer::fits(44_100, Speed::High, 0, 6));
        assert!(!Pacer::fits(44_100, Speed::High, 0, 5));
        assert!(Pacer::fits(96_000, Speed::Full, 0, 96));
        assert!(!Pacer::fits(192_000, Speed::Full, 0, 170));
        let mut p = Pacer::new(48_000, Speed::High, 0, 6);
        for _ in 0..1000 {
            p.follow(p.nominal + p.nominal / 100);
        }
        assert!((0..10_000).all(|_| p.next() <= 6));
    }

    fn heard(speed: Speed, packet: &[u8], nominal: u32) -> Option<f64> {
        let rate = Ear::new(speed).hear(packet, u64::from(nominal) << 16)?;
        Some(rate as f64 / 65_536.0)
    }

    #[test]
    fn feedback_is_understood_in_either_format() {
        let near = |got: Option<f64>, rate: f64| {
            let got = got.expect("not understood");
            assert!((got - rate).abs() < rate / 10_000.0, "{got} for {rate}");
        };
        // 10.14 frames per millisecond in 3 bytes, as full speed should.
        let full = ((44.1 * 16_384.0) as u32).to_le_bytes();
        near(heard(Speed::Full, &full[..3], 44_100), 44_100.0);
        // 16.16 per microframe in 4 bytes, as high speed should.
        let high = ((12.0 * 65_536.0) as u32).to_le_bytes();
        near(heard(Speed::High, &high, 96_000), 96_000.0);
        // The wrong way round, and per millisecond at high speed.
        let swapped = ((44.1 * 65_536.0) as u32).to_le_bytes();
        near(heard(Speed::Full, &swapped, 44_100), 44_100.0);
        let swapped = ((5.5125 * 16_384.0) as u32).to_le_bytes();
        near(heard(Speed::High, &swapped[..3], 44_100), 44_100.0);
        near(
            heard(
                Speed::High,
                &((48.0 * 65_536.0) as u32).to_le_bytes(),
                48_000,
            ),
            48_000.0,
        );
    }

    #[test]
    fn senseless_feedback_is_not_followed() {
        assert_eq!(heard(Speed::High, &[], 48_000), None);
        assert_eq!(heard(Speed::High, &[1, 2], 48_000), None);
        assert_eq!(heard(Speed::High, &[0, 0, 0, 0], 48_000), None);
        assert_eq!(heard(Speed::High, &[3, 0, 0, 0], 48_000), None);
        // A value between two powers is not stretched to fit.
        let odd = ((6.0 * 1.4 * 65_536.0) as u32).to_le_bytes();
        assert_eq!(heard(Speed::High, &odd, 48_000), None);
        // One that fits but is too far off only moves the rate a little.
        let mut p = Pacer::new(48_000, Speed::High, 0, 100);
        for _ in 0..1000 {
            p.follow(p.nominal + p.nominal / 9);
        }
        assert!(p.rate() <= 48_240.0 && p.rate() > 48_200.0, "{}", p.rate());
    }
}
