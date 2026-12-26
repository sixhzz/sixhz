//! A simulated DAC, with a time of its own that only moves when the driver sleeps, and the real
//! engine playing to it.

use super::desc::tests::{first, second};
use super::*;
use crate::crossfeed::Crossfeed;
use crate::decode::tests::noise;
use crate::eq::{Equalizer, Mode, Parametric};
use crate::output::{Chain, Change, Devices, Engine, LOST, Port, change, stages, summary};
use crate::player::{Chunk, Play, test_control};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use std::sync::mpsc::{self, Receiver, SyncSender};

/// How a DAC works out the feedback it gives.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Says {
    Nothing,
    /// The rate of its clock, as most do.
    Rate,
    /// More or less by how full its buffer is.
    Level,
    /// One sample a millisecond more or less, the crudest way.
    Jumps,
}

/// The state of the DAC and of the kernel it is plugged into.
struct Sim {
    raw: Vec<u8>,
    speed: Option<Speed>,
    begin: Instant,
    /// Time since then, in nanoseconds, and the ticks of the bus already done.
    time: u64,
    ticks: u64,
    ranges: Vec<u32>,
    rate: u32,
    /// Requests that are refused, as (kind, request, value), and how many times more.
    stalls: Vec<(u8, u8, u16, u32)>,
    /// Volume and mute by channel.
    volume: HashMap<u8, i16>,
    mute: bool,
    top: i16,
    /// Interfaces of the kernel's driver, and those this program took.
    kernel: Vec<u8>,
    claimed: Vec<u8>,
    touched: Vec<u8>,
    busy: bool,
    settings: HashMap<u8, u8>,
    /// What `desc::parse` finds, to know the endpoints.
    way: Option<Alt>,
    sound: VecDeque<(Transfer, usize, usize)>,
    ears: VecDeque<(Transfer, usize)>,
    done: VecDeque<Transfer>,
    says: Says,
    /// Feedback in 10.14 and 3 bytes, against 16.16 and 4.
    short: bool,
    /// How far off its clock is, in millionths.
    off: f64,
    /// Frames in the DAC's own buffer, and how far that went, once it plays.
    level: f64,
    plays: bool,
    lowest: f64,
    highest: f64,
    heard: Vec<u8>,
    /// Packets the bus found missing in the middle of the stream, and those with odd lengths.
    gaps: u32,
    odd: u32,
    unplugged: bool,
    panics: bool,
}

#[derive(Clone)]
struct Fake(Rc<RefCell<Sim>>);

const ENODEV: i32 = 19;
const EPIPE: i32 = 32;

impl Fake {
    fn new(raw: Vec<u8>, speed: Speed, ranges: &[u32]) -> Fake {
        let interfaces = desc::parse(&raw, None).interfaces;
        Fake(Rc::new(RefCell::new(Sim {
            raw,
            speed: Some(speed),
            begin: Instant::now(),
            time: 0,
            ticks: 0,
            ranges: ranges.to_vec(),
            rate: 48_000,
            stalls: Vec::new(),
            volume: HashMap::new(),
            mute: false,
            top: 0,
            kernel: interfaces,
            claimed: Vec::new(),
            touched: Vec::new(),
            busy: false,
            settings: HashMap::new(),
            way: None,
            sound: VecDeque::new(),
            ears: VecDeque::new(),
            done: VecDeque::new(),
            says: Says::Rate,
            short: false,
            off: 0.0,
            level: 0.0,
            plays: false,
            lowest: f64::MAX,
            highest: 0.0,
            heard: Vec::new(),
            gaps: 0,
            odd: 0,
            unplugged: false,
            panics: false,
        })))
    }

    /// A class 2 DAC at high speed with 16, 24 and 32 bits.
    fn hifi() -> Fake {
        let raw = second(&[(1, 2, 16), (2, 3, 24), (3, 4, 32)], 1024, 1);
        Fake::new(
            raw,
            Speed::High,
            &[44_100, 48_000, 88_200, 96_000, 176_400, 192_000],
        )
    }

    fn set(&self, change: impl FnOnce(&mut Sim)) {
        change(&mut self.0.borrow_mut());
    }

    fn get<T>(&self, look: impl FnOnce(&Sim) -> T) -> T {
        look(&self.0.borrow())
    }

    /// What it played, as samples of 32 bits.
    fn samples(&self) -> Vec<i32> {
        let s = self.0.borrow();
        let store = s.way.as_ref().unwrap().store as usize / 8;
        s.heard
            .chunks(store)
            .map(|b| {
                let mut full = [0; 4];
                full[4 - store..].copy_from_slice(b);
                i32::from_le_bytes(full)
            })
            .collect()
    }
}

impl Sim {
    fn frame(&self) -> usize {
        self.way.as_ref().map_or(4, |w| w.store as usize / 4)
    }

    fn tick(&mut self) {
        self.ticks += 1;
        let Some(way) = self.way.clone() else {
            return;
        };
        let speed = self.speed.unwrap_or(Speed::High);
        let per_tick = f64::from(self.rate) / f64::from(speed.ticks());
        if self.ticks.is_multiple_of(1 << way.data.shift()) {
            self.packet(way.data.capacity(speed));
        }
        // It begins to play with two milliseconds.
        let ms = f64::from(self.rate) / 1000.0;
        self.plays |= self.level >= 2.0 * ms;
        if self.plays && !self.sound.is_empty() {
            self.level -= per_tick * (1.0 + self.off / 1e6);
            self.lowest = self.lowest.min(self.level);
            self.highest = self.highest.max(self.level);
        }
        if let Some(from) = way.feedback
            && self.ticks.is_multiple_of(1 << from.shift())
        {
            let wants = match self.says {
                Says::Nothing => 0.0,
                Says::Rate => per_tick * (1.0 + self.off / 1e6),
                // All of the difference within 10 ms.
                Says::Level => per_tick + (2.0 * ms - self.level) / 10.0 * per_tick / ms,
                Says::Jumps if self.level < 2.0 * ms => per_tick + per_tick / ms,
                Says::Jumps => per_tick - per_tick / ms,
            };
            let point = if self.short { 16_384.0 } else { 65_536.0 };
            let value = ((wants * point) as u32).to_le_bytes();
            self.ear(&value[..if self.short { 3 } else { 4 }]);
        }
    }

    fn packet(&mut self, most: u32) {
        let frame = self.frame();
        let Some((transfer, next, at)) = self.sound.front_mut() else {
            self.gaps += u32::from(self.plays);
            return;
        };
        let packet = &mut transfer.packets[*next];
        let bytes = &transfer.data[*at..*at + packet.length as usize];
        if packet.length > most || !bytes.len().is_multiple_of(frame) {
            self.odd += 1;
        }
        self.heard.extend_from_slice(bytes);
        self.level += (bytes.len() / frame) as f64;
        packet.actual = packet.length;
        *at += packet.length as usize;
        *next += 1;
        if *next == transfer.packets.len() {
            let (transfer, ..) = self.sound.pop_front().unwrap();
            self.done.push_back(transfer);
        }
    }

    fn ear(&mut self, value: &[u8]) {
        let Some((transfer, next)) = self.ears.front_mut() else {
            return;
        };
        let at: u32 = transfer.packets[..*next].iter().map(|p| p.length).sum();
        if self.says != Says::Nothing {
            // More than the endpoint can send is cut.
            let value = &value[..value.len().min(transfer.packets[*next].length as usize)];
            transfer.data[at as usize..][..value.len()].copy_from_slice(value);
            transfer.packets[*next].actual = value.len() as u32;
        }
        *next += 1;
        if *next == transfer.packets.len() {
            let (transfer, _) = self.ears.pop_front().unwrap();
            self.done.push_back(transfer);
        }
    }

    fn answer(&mut self, ask: Ask, data: &mut [u8]) -> Result<usize, i32> {
        if let Some(stall) = (self.stalls.iter_mut())
            .find(|s| (s.0, s.1, s.2) == (ask.kind, ask.request, ask.value) && s.3 > 0)
        {
            stall.3 -= 1;
            return Err(EPIPE);
        }
        let mut put = |bytes: &[u8]| {
            let n = bytes.len().min(data.len());
            data[..n].copy_from_slice(&bytes[..n]);
            Ok(n)
        };
        if (ask.kind, ask.request) == (0x80, 8) {
            return put(&[1]);
        }
        let [low, unit] = ask.index.to_le_bytes();
        if ask.kind & 0x1F == 1 && !self.claimed.contains(&low) {
            return Err(16);
        }
        let [channel, control] = ask.value.to_le_bytes();
        let volume = self.volume.get(&channel).copied().unwrap_or(0);
        match (ask.kind, ask.request, unit, control) {
            // The clock and its selector.
            (0xA1, 1, 41, 1) => put(&self.rate.to_le_bytes()),
            (0xA1, 1, 41, 2) | (0xA1, 1, 40, 1) => put(&[1]),
            (0xA1, 2, 41, 1) => {
                let mut all = (self.ranges.len() as u16).to_le_bytes().to_vec();
                for &r in &self.ranges {
                    for n in [r, r, 0] {
                        all.extend(n.to_le_bytes());
                    }
                }
                put(&all)
            }
            (0x21, 1, 41, 1) => {
                self.rate = u32::from_le_bytes(data.try_into().unwrap());
                Ok(4)
            }
            // The rate of class 1, on the endpoint.
            (0x22, 1, _, 1) => {
                self.rate = u32::from_le_bytes([data[0], data[1], data[2], 0]);
                Ok(3)
            }
            (0xA2, 0x81, _, 1) => put(&self.rate.to_le_bytes()[..3]),
            // Volume and mute, of either class.
            (0xA1, 1 | 0x81, 9 | 10, 1) => put(&[u8::from(self.mute)]),
            (0x21, 1, 9 | 10, 1) => {
                self.mute = data[0] != 0;
                Ok(1)
            }
            (0xA1, 2, 10, 2) => {
                let mut all = vec![1, 0];
                for n in [-127 * 256, self.top, 256] {
                    all.extend(n.to_le_bytes());
                }
                put(&all)
            }
            (0xA1, 1 | 0x81, 9 | 10, 2) => put(&volume.to_le_bytes()),
            (0xA1, 0x82, 9, 2) => put(&(-127i16 * 256).to_le_bytes()),
            (0xA1, 0x83, 9, 2) => put(&self.top.to_le_bytes()),
            (0x21, 1, 9 | 10, 2) => {
                let to = i16::from_le_bytes([data[0], data[1]]);
                self.volume.insert(channel, to);
                Ok(2)
            }
            _ => Err(EPIPE),
        }
    }
}

fn os(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

impl Usb for Fake {
    fn descriptors(&self) -> io::Result<Vec<u8>> {
        Ok(self.0.borrow().raw.clone())
    }

    fn speed(&self) -> Option<Speed> {
        self.0.borrow().speed
    }

    fn control(&self, ask: Ask, data: &mut [u8]) -> io::Result<usize> {
        let mut s = self.0.borrow_mut();
        if s.unplugged {
            return Err(os(ENODEV));
        }
        s.answer(ask, data).map_err(os)
    }

    fn take(&self, interface: u8) -> io::Result<bool> {
        let mut s = self.0.borrow_mut();
        if s.busy && interface == 1 {
            return Err(os(16));
        }
        s.touched.push(interface);
        s.claimed.push(interface);
        let had = s.kernel.contains(&interface);
        s.kernel.retain(|&i| i != interface);
        Ok(had)
    }

    fn release(&self, interface: u8) {
        self.0.borrow_mut().claimed.retain(|&i| i != interface);
    }

    fn attach(&self, interface: u8) {
        let mut s = self.0.borrow_mut();
        assert!(s.claimed.is_empty(), "the driver would find a part missing");
        s.kernel.push(interface);
        s.kernel.sort_unstable();
    }

    fn select(&self, interface: u8, setting: u8) -> io::Result<()> {
        let mut s = self.0.borrow_mut();
        if s.unplugged {
            return Err(os(ENODEV));
        }
        assert!(s.claimed.contains(&interface));
        assert!(s.sound.is_empty(), "changed with sound on the way");
        s.settings.insert(interface, setting);
        let found = desc::parse(&s.raw, None).alts;
        let way = found
            .into_iter()
            .find(|a| (a.interface, a.setting) == (interface, setting));
        if let Some(way) = way {
            s.way = Some(way);
            (s.level, s.plays) = (0.0, false);
        }
        Ok(())
    }

    fn submit(&self, transfer: Transfer) -> io::Result<()> {
        let mut s = self.0.borrow_mut();
        if s.unplugged {
            return Err(os(ENODEV));
        }
        assert!(!s.panics, "the driver met something it did not expect");
        let bytes: usize = transfer.packets.iter().map(|p| p.length as usize).sum();
        assert!(bytes <= transfer.data.len() && transfer.packets.len() <= 128);
        if transfer.endpoint & 0x80 == 0 {
            assert_eq!(bytes, transfer.data.len());
            s.sound.push_back((transfer, 0, 0));
        } else {
            s.ears.push_back((transfer, 0));
        }
        Ok(())
    }

    fn reap(&self) -> io::Result<Option<Transfer>> {
        let mut s = self.0.borrow_mut();
        match s.done.pop_front() {
            None if s.unplugged => Err(os(ENODEV)),
            done => Ok(done),
        }
    }

    fn cancel(&self) {
        let mut s = self.0.borrow_mut();
        s.sound.clear();
        s.ears.clear();
        s.done.clear();
        (s.level, s.plays) = (0.0, false);
    }

    fn now(&self) -> Instant {
        let s = self.0.borrow();
        s.begin + Duration::from_nanos(s.time)
    }

    fn sleep(&self, time: Duration) {
        let mut s = self.0.borrow_mut();
        s.time += time.as_nanos() as u64;
        let one = 1_000_000_000 / u64::from(s.speed.unwrap_or(Speed::High).ticks());
        while !s.unplugged && (s.ticks + 1) * one <= s.time {
            s.tick();
        }
    }
}

const ID: &str = "usb:20b1:3086";

/// Android, with one DAC that may be plugged in.
#[derive(Clone)]
struct Phone {
    dac: Fake,
    there: Rc<RefCell<Option<Plugged>>>,
    book: Rc<RefCell<Book>>,
    opened: Rc<RefCell<Vec<String>>>,
    /// What the mixer of Android got.
    mixed: Rc<RefCell<Vec<f32>>>,
}

impl Host for Phone {
    fn plugged(&self, id: &str) -> Option<Plugged> {
        self.there.borrow().clone().filter(|p| p.id == id)
    }

    fn open(&self, id: &str) -> Result<Box<dyn Usb>, Trouble> {
        self.opened.borrow_mut().push(id.into());
        Ok(Box::new(self.dac.clone()))
    }

    fn volume(&self, id: &str) -> f32 {
        self.book.borrow().volume(id, 1.0)
    }

    fn begin(&self, id: &str, raised: bool) -> f32 {
        self.book.borrow_mut().begin(id, 1.0, raised)
    }

    fn learn(&self, id: &str, rates: Vec<u32>) {
        self.book.borrow_mut().learn(id, rates);
    }
}

/// The outputs of the phone: the DAC, and a mixer that keeps what it gets.
struct Outputs(Direct, Phone);

impl Devices for Outputs {
    fn default_id(&self) -> Option<String> {
        Some("android".into())
    }

    fn is_active(&self, id: &str) -> bool {
        id == "android" || self.0.is_active(id)
    }

    fn open(
        &self,
        id: &str,
        format: PcmFormat,
        _: bool,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath)> {
        if id == ID {
            return self.0.open(id, format, wide, rates);
        }
        self.1.opened.borrow_mut().push(id.into());
        let stream = Stream {
            port: Box::new(Mixer(self.1.mixed.clone())),
            format,
            rate: format.rate,
            resampler: None,
            converter: Converter {
                dither: Default::default(),
                errors: Vec::new(),
                channels: 2,
                makeup: 1.0,
                aligner: Default::default(),
                layout: Layout::Float32,
                source_bits: 16,
                equalized: false,
                rng: 1,
                copies: 1,
                fold: None,
                probe: crate::meter::Probe::default(),
            },
            exclusive: false,
            fallback: false,
            wide: false,
            started: false,
        };
        let path = SignalPath {
            device: "Celular".into(),
            source: format,
            exclusive: false,
            out_bits: 32,
            out_rate: format.rate,
            out_channels: 2,
            fallback: None,
        };
        Ok((stream, path))
    }

    fn ready(&self, id: &str) {
        self.0.ready(id);
    }

    fn rest(&self) {
        self.0.rest();
    }
}

struct Mixer(Rc<RefCell<Vec<f32>>>);

impl Port for Mixer {
    fn wait(&self, _: u32) -> bool {
        true
    }

    fn space(&self) -> Result<usize> {
        Ok(480)
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        let floats = bytes
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()));
        self.0.borrow_mut().extend(floats);
        Ok(())
    }

    fn pending(&self) -> u64 {
        0
    }

    fn start(&self) -> Result<()> {
        Ok(())
    }

    fn drain(&self) {}

    fn stop(&self) {}
}

struct Rig {
    engine: Engine,
    chunks: SyncSender<Chunk>,
    plays: Receiver<Play>,
    phone: Phone,
    dac: Fake,
}

impl Rig {
    /// Playing to `dac`, whose volume is remembered as `volume`.
    fn new(dac: &Fake, volume: Option<f32>) -> Rig {
        let phone = Phone {
            dac: dac.clone(),
            there: Rc::default(),
            book: Rc::default(),
            opened: Rc::default(),
            mixed: Rc::default(),
        };
        if let Some(volume) = volume {
            phone.book.borrow_mut().set_volume(ID, volume);
        }
        let (control, plays) = test_control();
        control.shared.choose_output(ID);
        control.shared.paused.store(false, Release);
        let (chunks, rx) = mpsc::sync_channel(64);
        let direct = Direct::new(control.shared.clone(), Box::new(phone.clone()));
        let outputs = Outputs(direct, phone.clone());
        let mut engine = Engine::new(control, rx, Box::new(outputs));
        engine.settle = Duration::ZERO;
        engine.retry_wait = Duration::from_millis(1);
        let rig = Rig {
            engine,
            chunks,
            plays,
            phone,
            dac: dac.clone(),
        };
        rig.plug("/dev/bus/usb/001/002", true);
        rig
    }

    fn plug(&self, path: &str, allowed: bool) {
        self.phone.there.replace(Some(Plugged {
            id: ID.into(),
            name: "DAC de teste".into(),
            path: path.into(),
            allowed,
        }));
        self.engine.shared.devices.fetch_add(1, AcqRel);
    }

    fn send(&self, format: PcmFormat, samples: &[i32]) {
        let channels = usize::from(format.channels);
        let part = format.rate as usize / 10 * channels;
        for (i, samples) in samples.chunks(part).enumerate() {
            self.chunks
                .try_send(Chunk {
                    generation: self.engine.shared.generation.load(Acquire),
                    uid: 7,
                    turn: 0,
                    format,
                    start: (i * part / channels) as u64,
                    samples: samples.to_vec(),
                    level: 1.0,
                    end: false,
                    mixed: false,
                    pace: 1.0,
                })
                .unwrap();
        }
    }

    /// Runs until the DAC got `frames`.
    fn run(&mut self, frames: usize) {
        for _ in 0..20_000 {
            if self.dac.get(|s| s.heard.len() / s.frame()) >= frames {
                return;
            }
            self.engine.turn();
        }
        panic!("the sound stopped: {:?}", self.engine.shared.error());
    }

    fn opened(&self) -> Vec<String> {
        self.phone.opened.borrow().clone()
    }

    fn path(&self) -> SignalPath {
        self.engine.path.clone().expect("nothing is open")
    }

    /// Plays `seconds` of noise and compares all of it, after the silence and the fade at the
    /// start, with what the DAC got.
    fn exact(&mut self, rate: u32, bits: u32) {
        let format = stereo(rate, bits);
        let samples = noise(2 * rate as usize, bits);
        self.send(format, &samples);
        self.run(rate as usize);
        let heard = self.dac.samples();
        let lead = 2 * (rate as usize * 80 / 1000);
        assert!(heard[..lead].iter().all(|&s| s == 0), "no silence first");
        let sound = &heard[lead..];
        let fade = 2 * (rate as usize / 100);
        assert_eq!(sound[fade..], samples[fade..sound.len()], "not bit-exact");
        let path = self.path();
        assert!(path.exclusive && path.bit_perfect(true), "{path:?}");
        assert_eq!(
            (path.out_rate, path.device.as_str()),
            (rate, "DAC de teste")
        );
        assert_eq!(self.dac.get(|s| (s.gaps, s.odd)), (0, 0));
    }

    /// Everything went back to Android as it was.
    fn assert_given_back(&self) {
        self.dac.get(|s| {
            assert!(s.claimed.is_empty(), "still claimed: {:?}", s.claimed);
            assert_eq!(s.kernel, desc::parse(&s.raw, None).interfaces);
            assert!(s.sound.is_empty() && s.ears.is_empty());
            assert!(!s.touched.contains(&3), "the buttons were touched");
            assert!(s.unplugged || s.settings.values().all(|&setting| setting == 0));
        });
    }
}

fn stereo(rate: u32, bits: u32) -> PcmFormat {
    PcmFormat {
        rate,
        channels: 2,
        bits: Some(bits),
        dsd: None,
    }
}

fn plain(source: &str) -> Chain {
    Chain {
        source: source.into(),
        lossy: false,
        replay_gain: None,
        equalized: false,
        crossfeed: Crossfeed::Off,
        gain: 1.0,
        cast: None,
        wireless: None,
        extras: Vec::new(),
        shaping: Default::default(),
    }
}

#[test]
fn files_at_full_volume_reach_the_dac_bit_exact() {
    for (rate, bits) in [(44_100, 16), (96_000, 24), (192_000, 24), (88_200, 32)] {
        let dac = Fake::hifi();
        let mut rig = Rig::new(&dac, Some(1.0));
        rig.exact(rate, bits);
        let store = dac.get(|s| s.way.as_ref().unwrap().store);
        assert_eq!(store, bits, "the smallest that holds it");
        let path = rig.path();
        let all = stages(Some(&path), &plain("FLAC"));
        assert_eq!(summary(Some(&path), &plain("FLAC"), &all), "Bit-perfect");
    }
}

#[test]
fn a_full_speed_adapter_gets_24_bits_exact_in_three_bytes() {
    let raw = first(3, 24, 600, 0x09, &[44_100, 48_000, 96_000]);
    for (rate, bits) in [(44_100, 16), (48_000, 24), (96_000, 24)] {
        let dac = Fake::new(raw.clone(), Speed::Full, &[]);
        dac.set(|s| s.says = Says::Nothing);
        let mut rig = Rig::new(&dac, Some(1.0));
        rig.exact(rate, bits);
        // Without feedback the packets average to the rate itself.
        let (heard, ticks) = dac.get(|s| (s.heard.len() / s.frame(), s.ticks));
        let most = ticks as f64 * f64::from(rate) / 1000.0;
        assert!(heard as f64 <= most + f64::from(rate) / 100.0);
        assert_eq!(dac.get(|s| s.rate), rate);
    }
}

#[test]
fn super_speed_and_odd_depths_work_too() {
    // 32 bits stored, of which 24 count.
    let raw = second(&[(1, 4, 24)], 1024, 4);
    let dac = Fake::new(raw, Speed::Super, &[44_100, 96_000]);
    let mut rig = Rig::new(&dac, Some(1.0));
    rig.exact(44_100, 16);
    assert_eq!(rig.path().out_bits, 24);
    assert_eq!(dac.get(|s| s.way.as_ref().unwrap().store), 32);
}

#[test]
fn a_mono_file_is_heard_on_both_sides() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(1.0));
    let format = PcmFormat {
        channels: 1,
        ..stereo(44_100, 16)
    };
    let samples = noise(44_100, 16);
    rig.send(format, &samples);
    rig.run(22_050);
    let heard = dac.samples();
    let sound = &heard[2 * 3528..];
    for (i, pair) in sound.chunks(2).enumerate().skip(441) {
        assert_eq!(pair, [samples[i]; 2]);
    }
}

#[test]
fn surround_goes_to_a_stereo_dac_mixed_into_two_channels() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(1.0));
    let format = PcmFormat {
        channels: 6,
        ..stereo(48_000, 24)
    };
    // Only the left one sounds, and the subwoofer.
    let level = 1 << 28;
    let samples = [level, 0, 0, level, 0, 0].repeat(48_000);
    rig.send(format, &samples);
    rig.run(24_000);
    let path = rig.path();
    assert!(path.folded() && !path.bit_perfect(true));
    assert_eq!(stages(Some(&path), &plain("FLAC"))[1].name, "Canais");
    let heard = dac.samples();
    let wanted = f64::from(level) / (1.0 + 2f64.sqrt());
    for pair in heard[2 * 4800..].chunks(2) {
        assert!((f64::from(pair[0]) - wanted).abs() < 1024.0, "{pair:?}");
        assert!(pair[1].abs() < 1024, "{pair:?}");
    }
}

#[test]
fn surround_reaches_a_dac_that_has_the_channels() {
    let mut raw = second(&[(1, 3, 24)], 1024, 1);
    // Its only format has six channels.
    let general = [0x24, 1, 2, 0, 1, 1, 0, 0, 0, 2, 3];
    let at = raw.windows(11).position(|w| w == general).unwrap();
    raw[at + 9] = 6;
    let dac = Fake::new(raw, Speed::High, &[48_000]);
    let rig = Rig::new(&dac, Some(1.0));
    let format = PcmFormat {
        channels: 6,
        ..stereo(48_000, 24)
    };
    let opened = rig.engine.devices.open(ID, format, true, false, &[48_000]);
    let (stream, path) = opened.unwrap();
    assert_eq!((stream.frame_bytes(), path.out_channels), (18, 6));
    assert!(path.bit_perfect(true));
    drop(stream);
    // A stereo file does not fit it.
    let opened = (rig.engine.devices).open(ID, stereo(48_000, 24), true, false, &[48_000]);
    let trouble = opened.err().unwrap();
    let said = trouble.downcast_ref::<Trouble>().unwrap().said();
    assert!(said.contains("48 kHz com 2 canais"), "{said}");
    rig.assert_given_back();
}

fn dsd(way: dsd::Way) -> PcmFormat {
    let (rate, bits) = match way {
        dsd::Way::Native => (88_200, 32),
        _ => (176_400, 24),
    };
    PcmFormat {
        dsd: Some(way),
        ..stereo(rate, bits)
    }
}

/// Tells the engine's player which track plays, as when it was started by a listener.
fn playing(rig: &Rig) {
    let status = crate::player::Status {
        uid: 7,
        frame: 0,
        rate: 44_100,
        turn: 0,
        pace: 1.0,
    };
    let shared = &rig.engine.shared;
    shared.set_status(status, shared.generation.load(Acquire));
}

#[test]
fn dsd_reaches_the_dac_as_it_is_between_dsd_silence() {
    for way in [dsd::Way::Dop, dsd::Way::Native] {
        let dac = Fake::hifi();
        let mut rig = Rig::new(&dac, Some(1.0));
        dac.set(|s| s.ranges.push(88_200));
        rig.engine.shared.choose_dsd(way);
        // The volume of the DAC is known from before.
        rig.engine.shared.set_direct_volume(1.0);
        let format = dsd(way);
        let mut samples = Vec::new();
        dsd::silence(way, format.rate as usize, 2, &mut false, &mut samples);
        for (i, s) in samples.iter_mut().enumerate() {
            *s ^= (i as i32 % 200) << 8;
        }
        rig.send(format, &samples);
        rig.run(format.rate as usize / 2);
        let heard = match way {
            // The bytes come in the order of time.
            dsd::Way::Native => dac.samples().into_iter().map(i32::swap_bytes).collect(),
            _ => dac.samples(),
        };
        let lead = 2 * (format.rate as usize * 80 / 1000);
        let mut silence = Vec::new();
        dsd::silence(way, 2, 2, &mut false, &mut silence);
        for (s, quiet) in heard[..lead].iter().zip(silence.iter().cycle()) {
            assert_eq!(s, quiet, "{way:?}");
        }
        let sound = &heard[lead..];
        assert_eq!(sound, &samples[..sound.len()], "{way:?}");
        let path = rig.path();
        assert!(path.bit_perfect(true) && path.source.dsd == Some(way));
        let setting = dac.get(|s| s.way.as_ref().unwrap().setting);
        assert_eq!(setting, if way == dsd::Way::Native { 9 } else { 2 });
    }
}

#[test]
fn dsd_is_never_played_when_the_volume_is_not_full() {
    for (before, after) in [(0.3, 0.3), (1.0, 0.5)] {
        let dac = Fake::hifi();
        let mut rig = Rig::new(&dac, Some(before));
        rig.engine.shared.choose_dsd(dsd::Way::Dop);
        rig.engine.shared.set_direct_volume(1.0);
        playing(&rig);
        let format = dsd(dsd::Way::Dop);
        let mut samples = Vec::new();
        dsd::silence(dsd::Way::Dop, 88_200, 2, &mut false, &mut samples);
        rig.send(format, &samples);
        if before == 1.0 {
            rig.run(20_000);
            assert!(rig.plays.try_recv().is_err());
        }
        rig.engine.shared.set_direct_volume(after);
        let generation = rig.engine.shared.generation.load(Acquire);
        for _ in 0..4 {
            rig.engine.turn();
        }
        // It is read again, now as PCM, and the rest of the DSD is thrown away.
        assert!(rig.plays.try_recv().is_ok(), "from {before}");
        assert!(rig.engine.shared.generation.load(Acquire) > generation);
        assert_eq!(rig.engine.shared.dsd_way(), dsd::Way::Pcm);
        let got = dac.get(|s| s.heard.len());
        rig.engine.turn();
        assert_eq!(dac.get(|s| s.heard.len()), got);
    }
}

#[test]
fn a_dac_without_dsd_gets_it_another_way() {
    // 16 bits only: neither DoP nor the raw format, which is taken out.
    let mut raw = second(&[(1, 2, 16)], 1024, 1);
    let general = [0x24, 1, 2, 0, 1, 0, 0, 0, 0x80];
    let at = raw.windows(9).position(|w| w == general).unwrap();
    raw[at + 8] = 0;
    let dac = Fake::new(raw, Speed::High, &[44_100, 88_200, 176_400]);
    let mut rig = Rig::new(&dac, Some(1.0));
    rig.engine.shared.choose_dsd(dsd::Way::Native);
    rig.engine.shared.set_direct_volume(1.0);
    playing(&rig);
    for way in [dsd::Way::Native, dsd::Way::Dop] {
        assert_eq!(rig.engine.shared.dsd_way(), way);
        rig.send(dsd(way), &vec![0x0569_6900; 17_640]);
        rig.engine.turn();
        assert!(rig.plays.try_recv().is_ok(), "{way:?}");
    }
    assert_eq!(rig.engine.shared.dsd_way(), dsd::Way::Pcm);
    assert!(!rig.engine.shared.paused.load(Acquire));
}

#[test]
fn a_dac_without_44_1_gets_it_resampled() {
    let raw = second(&[(1, 2, 16), (2, 3, 24)], 1024, 1);
    let dac = Fake::new(raw, Speed::High, &[48_000, 96_000]);
    let mut rig = Rig::new(&dac, Some(1.0));
    let tone = |rate: u32, frames: usize| -> Vec<i32> {
        let one = |i: usize| {
            let t = i as f64 / f64::from(rate);
            (((2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 16_384.0) as i32) << 16
        };
        (0..frames).flat_map(|i| [one(i); 2]).collect()
    };
    rig.send(stereo(44_100, 16), &tone(44_100, 44_100));
    rig.run(90_000);
    let path = rig.path();
    assert_eq!((path.out_rate, path.out_bits), (96_000, 24));
    assert!(path.resampled() && !path.bit_perfect(true));
    assert_eq!(stages(Some(&path), &plain("FLAC"))[1].name, "Reamostragem");
    let (heard, ideal) = (dac.samples(), tone(96_000, 80_000));
    let sound = &heard[2 * 7680..];
    let worst = (2 * 960..ideal.len())
        .map(|i| (f64::from(sound[i]) - f64::from(ideal[i])).abs())
        .fold(0.0, f64::max);
    assert!(worst < 2e-4 * 2_147_483_648.0, "{worst}");
}

#[test]
fn a_rate_the_dac_lists_and_refuses_is_left_for_another() {
    let dac = Fake::hifi();
    // It never changes to another rate than the one it has, whatever it says.
    dac.set(|s| s.stalls = vec![(0x21, 1, 0x0100, u32::MAX)]);
    let mut rig = Rig::new(&dac, Some(1.0));
    rig.send(stereo(44_100, 16), &noise(2 * 44_100, 16));
    rig.run(20_000);
    assert_eq!(rig.path().out_rate, 48_000);
}

#[test]
fn a_dac_that_stalls_some_requests_still_plays() {
    let dac = Fake::hifi();
    dac.set(|s| {
        s.stalls = vec![
            // The rate once; its range, its volume and its validity always.
            (0x21, 1, 0x0100, 1),
            (0xA1, 2, 0x0100, u32::MAX),
            (0xA1, 1, 0x0200, u32::MAX),
            (0x80, 8, 0, u32::MAX),
        ];
    });
    Rig::new(&dac, Some(1.0)).exact(44_100, 16);

    let raw = first(3, 24, 600, 0x09, &[44_100, 48_000]);
    let dac = Fake::new(raw, Speed::Full, &[]);
    // It cannot say its rate.
    dac.set(|s| s.stalls = vec![(0xA2, 0x81, 0x0100, u32::MAX)]);
    Rig::new(&dac, Some(1.0)).exact(44_100, 16);
}

/// Plays silence straight through the driver for `seconds`, in the DAC's own time.
fn long_run(dac: &Fake, rate: u32, seconds: u64) {
    let opened = Dac::open(Box::new(dac.clone())).unwrap();
    let (alt, rate) = opened.set_up(stereo(rate, 24), false, &[rate]).unwrap();
    let way = Way {
        data: alt.data,
        feedback: alt.feedback,
        speed: opened.speed,
        rate,
        frame_bytes: alt.store as usize / 4,
        silence: vec![0; alt.store as usize / 2],
    };
    let wire = Wire::new(opened, way);
    let end = dac.now() + Duration::from_secs(seconds);
    let mut started = false;
    while dac.now() < end {
        if started {
            assert!(wire.wait(1000));
        }
        let space = wire.space().unwrap();
        wire.write(&vec![0; space * alt.store as usize / 4])
            .unwrap();
        if !started {
            wire.start().unwrap();
            started = true;
        }
        // The whole of it is not kept.
        dac.set(|s| s.heard.clear());
    }
    let queued = Duration::from_secs_f64(wire.pending() as f64 / f64::from(rate));
    assert!(queued >= Duration::from_millis(100) && queued <= Duration::from_millis(170));
}

#[test]
fn feedback_steers_the_rate_for_minutes_without_drift() {
    let high = second(&[(1, 3, 24)], 1024, 1);
    let full = first(3, 24, 600, 0x05, &[48_000]);
    for (raw, speed, rate) in [(&high, Speed::High, 44_100), (&full, Speed::Full, 48_000)] {
        for says in [Says::Rate, Says::Level, Says::Jumps] {
            for (off, short) in [(400.0, false), (-400.0, true)] {
                let dac = Fake::new(raw.clone(), speed, &[rate]);
                dac.set(|s| (s.says, s.off, s.short) = (says, off, short));
                long_run(&dac, rate, 180);
                let ms = f64::from(rate) / 1000.0;
                let (low, high) = dac.get(|s| (s.lowest / ms, s.highest / ms));
                let what = format!("{says:?} {speed:?} {off}: from {low:.2} to {high:.2} ms");
                assert!(low > 0.0, "ran dry. {what}");
                assert!(high < 4.0, "ran over. {what}");
                assert_eq!(dac.get(|s| (s.gaps, s.odd)), (0, 0), "{what}");
            }
        }
    }
}

#[test]
fn a_dac_without_useful_feedback_gets_the_plain_rate() {
    let dac = Fake::hifi();
    dac.set(|s| s.says = Says::Nothing);
    Rig::new(&dac, Some(1.0)).exact(44_100, 16);
}

#[test]
fn a_new_dac_begins_low_and_nothing_ever_jumps() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    let format = stereo(44_100, 16);
    let loud = vec![i32::MAX & !0xFFFF; 2 * 44_100];
    rig.send(format, &loud);
    rig.run(30_000);
    // 20% is an amplitude of 0.008.
    let most = |dac: &Fake| {
        dac.samples()
            .iter()
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap()
    };
    let low = (0.0081 * 2_147_483_648.0) as u32;
    assert!(most(&dac) <= low && most(&dac) > low / 10 * 9);
    // The volume of the app for Android's mixer is at the top all along.
    assert_eq!(rig.engine.shared.gain(), 1.0);
    assert!(rig.path().out_bits > 16, "turned down without room");

    // Paused, played again and after an error: the same volume.
    rig.engine.shared.paused.store(true, Release);
    std::thread::current().unpark();
    rig.engine.turn();
    rig.assert_given_back();
    rig.engine.shared.paused.store(false, Release);
    rig.send(format, &loud);
    rig.run(60_000);
    assert!(most(&dac) <= low);
    assert_eq!(rig.phone.book.borrow().volume(ID, 1.0), Book::FIRST);
}

#[test]
fn a_volume_that_changes_is_followed_within_the_queue() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(0.5));
    rig.send(stereo(44_100, 16), &vec![1 << 30; 2 * 44_100]);
    rig.run(10_000);
    let before = dac.samples().len() / 2;
    rig.engine.shared.set_direct_volume(0.25);
    rig.run(before + 44_100 * 180 / 1000);
    let last = *dac.samples().last().unwrap();
    let wanted = f64::from(1 << 30) * 0.25f64.powi(3);
    assert!(
        (f64::from(last) / wanted - 1.0).abs() < 0.01,
        "{last} for {wanted}"
    );
}

#[test]
fn unplugging_pauses_and_plugging_in_again_plays_at_the_same_volume() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    let format = stereo(44_100, 16);
    rig.send(format, &noise(2 * 44_100, 16));
    rig.run(20_000);
    // The kernel knows at once; Android still lists it.
    dac.set(|s| s.unplugged = true);
    rig.engine.turn();
    let shared = rig.engine.shared.clone();
    assert!(shared.paused.load(Acquire), "it went on");
    assert_eq!(shared.error().as_deref(), Some(LOST));
    assert_eq!(rig.opened(), [ID], "it went on somewhere else");
    assert!(rig.plays.try_recv().is_err());
    assert!(dac.get(|s| s.claimed.is_empty()));
    assert!(!rig.engine.devices.is_active(ID));

    dac.set(|s| {
        s.unplugged = false;
        s.kernel = vec![0, 1];
        s.settings.clear();
        s.heard.clear();
    });
    rig.plug("/dev/bus/usb/001/003", true);
    assert!(rig.engine.devices.is_active(ID));
    shared.paused.store(false, Release);
    rig.send(format, &noise(2 * 44_100, 16));
    rig.run(10_000);
    assert_eq!(rig.opened(), [ID, ID]);
    assert_eq!(rig.phone.book.borrow().volume(ID, 1.0), Book::FIRST);
}

#[test]
fn unplugging_while_the_dac_is_set_up_is_also_a_loss() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    dac.set(|s| s.unplugged = true);
    rig.phone.there.take();
    rig.engine.used = Some(ID.into());
    rig.send(stereo(44_100, 16), &noise(2 * 4410, 16));
    rig.engine.turn();
    assert_eq!(rig.engine.shared.error().as_deref(), Some(LOST));
    assert!(rig.opened().is_empty());
}

#[test]
fn without_permission_the_mixer_plays_until_it_is_given() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    rig.plug("/dev/bus/usb/001/002", false);
    let format = stereo(44_100, 16);
    rig.send(format, &noise(2 * 8820, 16));
    for _ in 0..5 {
        rig.engine.turn();
    }
    assert_eq!(rig.opened(), ["android"]);
    assert!(
        dac.get(|s| s.touched.is_empty()),
        "touched without permission"
    );
    // Asked for by hand it says why.
    let refused = (rig.engine.devices).open(ID, format, true, false, &[44_100]);
    let trouble = refused.err().unwrap().downcast::<Trouble>().unwrap();
    assert_eq!(trouble, Trouble::NotAllowed);

    rig.plug("/dev/bus/usb/001/002", true);
    rig.engine.turn();
    // The engine reads again from what was heard, which then goes to the DAC.
    rig.plays.try_recv().expect("it did not move to the DAC");
    rig.send(format, &noise(2 * 44_100, 16));
    rig.run(10_000);
    assert_eq!(rig.opened(), ["android", ID]);
    assert_eq!(change("android", true, Some(ID)), Change::Move);
}

/// The largest difference between two samples of the left side.
fn steepest(samples: impl Iterator<Item = f64>) -> f64 {
    let left: Vec<f64> = samples.step_by(2).collect();
    left.windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f64::max)
}

#[test]
fn moving_between_the_mixer_and_the_dac_never_jumps_in_level() {
    const FULL: f64 = 2_147_483_648.0;
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    rig.plug("/dev/bus/usb/001/002", false);
    let format = stereo(44_100, 24);
    // As loud as a file can be, all the time.
    let loud = vec![i32::MAX & !0xFF; 2 * 44_100];
    rig.send(format, &loud);
    for _ in 0..20 {
        rig.engine.turn();
    }
    let mixed = rig.phone.mixed.clone();
    assert!(mixed.borrow().last().unwrap() > &0.99);

    // The question is answered while it plays: the mixer fades out, and the DAC comes in from
    // silence, up to its own low volume.
    rig.plug("/dev/bus/usb/001/002", true);
    rig.engine.turn();
    rig.plays.try_recv().expect("it did not move to the DAC");
    let before = mixed.borrow().len();
    rig.send(format, &loud);
    rig.run(20_000);
    assert_eq!(mixed.borrow().len(), before, "both played");
    let all = |v: &RefCell<Vec<f32>>| v.borrow().iter().map(|&s| f64::from(s)).collect::<Vec<_>>();
    assert!(all(&mixed).last().unwrap().abs() < 0.01, "cut, not faded");
    // A fade takes 10 ms: at 44.1 kHz that is 441 steps.
    let step = 1.1 / 441.0;
    assert!(steepest(all(&mixed).into_iter()) < step);
    let heard = || dac.samples().into_iter().map(|s| f64::from(s) / FULL);
    let low = f64::from(Book::FIRST).powi(3);
    let most = heard().fold(0.0, f64::max);
    assert!(most < low * 1.01 && most > low * 0.99, "{most} for {low}");
    assert!(steepest(heard()) < low * step);

    // And back, as when another output is chosen: the gain of one never reaches the other.
    let shared = rig.engine.shared.clone();
    shared.choose_output("android");
    shared.config_version.fetch_add(1, AcqRel);
    shared.generation.fetch_add(1, AcqRel);
    rig.send(format, &loud);
    for _ in 0..20 {
        rig.engine.turn();
    }
    rig.assert_given_back();
    assert!(
        heard().next_back().unwrap().abs() < low * 0.02,
        "cut, not faded"
    );
    assert!(heard().fold(0.0, f64::max) < low * 1.01, "the DAC got loud");
    assert_eq!(rig.opened(), ["android", ID, "android"]);
    let again = all(&mixed)[before..].to_vec();
    assert!(again[0].abs() < 0.01 && again.last().unwrap() > &0.99);
    assert!(steepest(again.into_iter()) < step);
}

#[test]
fn everything_that_shapes_the_sound_acts_on_the_dac_too_and_ends_bit_perfect() {
    let format = stereo(44_100, 24);
    // Only the left side has sound, the same all along.
    let left: Vec<i32> = (0..44_100).flat_map(|_| [1 << 29, 0]).collect();
    // What the DAC gets, left and right, once nothing moves any more; and the path.
    let play = |shape: Equalizer, level: f64, rate: Option<u32>| {
        let dac = Fake::hifi();
        let mut rig = Rig::new(&dac, Some(1.0));
        rig.engine.shared.shape(shape);
        rig.engine.shared.set_out_rate(rate);
        for samples in left.chunks(2 * 4410) {
            let chunk = Chunk {
                generation: 0,
                uid: 7,
                turn: 0,
                format,
                start: 0,
                samples: samples.to_vec(),
                level,
                end: false,
                mixed: false,
                pace: 1.0,
            };
            rig.chunks.try_send(chunk).unwrap();
        }
        rig.run(30_000);
        let heard = dac.samples();
        let of = |s: i32| f64::from(s) / f64::from(1 << 29);
        let end = &heard[heard.len() - 2..];
        ([of(end[0]), of(end[1])], rig.path())
    };
    let near = |a: f64, b: f64| (a - b).abs() < 0.002;

    let (sides, path) = play(Equalizer::default(), 1.0, None);
    assert!(sides == [1.0, 0.0] && path.bit_perfect(true));
    let said = |path: &SignalPath, chain: Chain| {
        let all = stages(Some(path), &chain);
        summary(Some(path), &chain, &all)
    };
    assert_eq!(said(&path, plain("FLAC")), "Bit-perfect");

    let lower = Equalizer {
        on: true,
        mode: Mode::Parametric,
        parametric: Parametric {
            preamp: -6.0206,
            ..Default::default()
        },
        ..Default::default()
    };
    let (sides, path) = play(lower, 1.0, None);
    assert!(near(sides[0], 0.5), "the equalizer: {sides:?}");
    let equalized = Chain {
        equalized: true,
        ..plain("FLAC")
    };
    assert_ne!(said(&path, equalized), "Bit-perfect");

    let right = Equalizer {
        balance: 1.0,
        ..Default::default()
    };
    let (sides, _) = play(right, 1.0, None);
    assert!(near(sides[0], 0.0), "the balance: {sides:?}");

    let crossed = Equalizer {
        crossfeed: Crossfeed::Strong,
        ..Default::default()
    };
    let (sides, path) = play(crossed, 1.0, None);
    assert!(sides[1] > 0.1, "the crossfeed: {sides:?}");
    let chain = Chain {
        crossfeed: Crossfeed::Strong,
        ..plain("FLAC")
    };
    assert_ne!(said(&path, chain), "Bit-perfect");

    let (sides, path) = play(Equalizer::default(), 0.5, None);
    assert!(near(sides[0], 0.5), "the even volume: {sides:?}");
    let chain = Chain {
        replay_gain: Some(-6.0),
        ..plain("FLAC")
    };
    assert_ne!(said(&path, chain), "Bit-perfect");

    let (sides, path) = play(Equalizer::default(), 1.0, Some(96_000));
    assert!(near(sides[0], 1.0), "the rate: {sides:?}");
    assert_eq!((path.source.rate, path.out_rate), (44_100, 96_000));
    assert_ne!(said(&path, plain("FLAC")), "Bit-perfect");
    // The volume of the sixhz counts as well.
    let chain = Chain {
        gain: 0.125,
        ..plain("FLAC")
    };
    assert!(!said(&path, chain).contains("perfect"));
}

#[test]
fn a_dac_in_use_by_another_app_says_so_and_keeps_its_driver() {
    let dac = Fake::hifi();
    dac.set(|s| s.busy = true);
    let mut rig = Rig::new(&dac, None);
    let format = stereo(44_100, 16);
    let refused = (rig.engine.devices).open(ID, format, true, false, &[44_100]);
    let trouble = refused.err().unwrap().downcast::<Trouble>().unwrap();
    assert!(trouble.said().starts_with("Outro app está usando o DAC."));
    rig.assert_given_back();
    // The music stops, rather than go on somewhere else.
    for _ in 0..=super::super::RETRIES {
        rig.send(format, &noise(2 * 4410, 16));
        rig.engine.turn();
    }
    assert!(rig.engine.shared.paused.load(Acquire));
    assert!(rig.opened().iter().all(|id| id == ID));
}

#[test]
fn a_pause_gives_the_dac_back_and_a_seek_does_not() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(1.0));
    let format = stereo(44_100, 16);
    rig.send(format, &noise(2 * 44_100, 16));
    rig.run(20_000);
    assert_eq!(dac.get(|s| s.claimed.clone()), [0, 1]);
    assert!(dac.get(|s| s.kernel.is_empty()));

    // A seek: the fade is heard to its end, and silence follows.
    rig.engine.shared.generation.fetch_add(1, AcqRel);
    rig.send(format, &noise(2 * 44_100, 16));
    rig.engine.turn();
    assert!(
        dac.samples()[dac.samples().len() - 200..]
            .iter()
            .all(|&s| s == 0)
    );
    rig.run(60_000);
    assert_eq!(rig.opened(), [ID]);

    rig.engine.shared.paused.store(true, Release);
    std::thread::current().unpark();
    rig.engine.turn();
    rig.assert_given_back();
    let heard = dac.samples();
    assert!(
        heard[heard.len() - 200..].iter().all(|&s| s == 0),
        "a click at the end"
    );
}

#[test]
fn when_the_music_runs_late_the_dac_gets_silence_and_then_all_of_it() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(1.0));
    let format = stereo(48_000, 24);
    let samples = noise(2 * 48_000, 24);
    let (early, late) = samples.split_at(48_000);
    rig.send(format, early);
    // Half a second of music, and one and a half of waiting.
    rig.run(96_000);
    rig.send(format, late);
    rig.run(150_000);
    let heard = dac.samples();
    let lead = 2 * 3840;
    assert_eq!(heard[lead + 960..lead + 48_000], early[960..]);
    let rest = &heard[lead + 48_000..];
    let silent = rest.iter().position(|&s| s != 0).unwrap();
    assert!(
        silent > 48_000 && rest[silent..].starts_with(&late[..40_000]),
        "{silent}"
    );
    assert_eq!(dac.get(|s| s.gaps), 0, "the DAC ran dry");
}

#[test]
fn a_track_at_another_rate_sets_the_dac_again_without_giving_it_back() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, Some(1.0));
    rig.send(stereo(44_100, 16), &noise(2 * 22_050, 16));
    rig.send(stereo(96_000, 24), &noise(2 * 48_000, 24));
    rig.run(22_050 + 40_000);
    assert_eq!(rig.path().out_rate, 96_000);
    assert_eq!(dac.get(|s| s.rate), 96_000);
    assert_eq!(rig.opened(), [ID], "opened twice");
}

#[test]
fn a_panic_leaves_nothing_behind() {
    let dac = Fake::hifi();
    let mut rig = Rig::new(&dac, None);
    let format = stereo(44_100, 16);
    rig.send(format, &noise(2 * 44_100, 16));
    rig.run(10_000);
    dac.set(|s| s.panics = true);
    rig.engine.turn();
    rig.assert_given_back();
}

#[test]
fn a_dac_left_very_low_is_turned_up_and_put_back() {
    for raw in [
        second(&[(1, 2, 16), (2, 3, 24)], 1024, 1),
        first(3, 24, 600, 0x09, &[44_100]),
    ] {
        let speed = if raw[3] == 2 {
            Speed::High
        } else {
            Speed::Full
        };
        let dac = Fake::new(raw, speed, &[44_100]);
        dac.set(|s| {
            s.top = 6 * 256;
            s.mute = true;
            s.volume = [(1, -60 * 256), (2, i16::MIN)].into();
        });
        // It was used before at 80%, when it was that low.
        let mut rig = Rig::new(&dac, Some(0.8));
        let format = stereo(44_100, 16);
        rig.send(format, &noise(2 * 44_100, 16));
        rig.run(10_000);
        dac.get(|s| {
            assert!(!s.mute);
            assert_eq!((s.volume[&1], s.volume[&2]), (0, 0), "0 dB, not its top");
        });
        let volume = |rig: &Rig| rig.phone.book.borrow().volume(ID, 1.0);
        assert_eq!(volume(&rig), Book::FIRST, "it got louder at once");

        rig.engine.shared.paused.store(true, Release);
        std::thread::current().unpark();
        rig.engine.turn();
        rig.assert_given_back();
        dac.get(|s| {
            assert!(s.mute);
            assert_eq!((s.volume[&1], s.volume[&2]), (-60 * 256, i16::MIN));
        });
        // From then on it is always turned up, and what the listener chose holds.
        rig.phone.book.borrow_mut().set_volume(ID, 0.5);
        rig.engine.shared.paused.store(false, Release);
        rig.send(format, &noise(2 * 44_100, 16));
        rig.run(60_000);
        assert_eq!(volume(&rig), 0.5);
    }
}

#[test]
fn the_dacs_own_volume_is_left_alone_unless_it_is_very_low_or_too_high() {
    let dac = Fake::hifi();
    dac.set(|s| {
        s.top = 6 * 256;
        s.volume = [(0, -10 * 256), (1, 3 * 256)].into();
    });
    let mut rig = Rig::new(&dac, Some(0.8));
    rig.exact_volume_check();
    dac.get(|s| assert_eq!((s.volume[&0], s.volume[&1]), (-10 * 256, 0)));
    assert_eq!(rig.phone.book.borrow().volume(ID, 1.0), 0.8);
}

impl Rig {
    fn exact_volume_check(&mut self) {
        self.send(stereo(44_100, 16), &noise(2 * 22_050, 16));
        self.run(10_000);
    }
}

#[test]
fn an_unknown_speed_is_guessed_from_what_fits() {
    let speed = |raw: &[u8]| guess(&desc::parse(raw, None));
    assert_eq!(speed(&first(3, 24, 600, 0x09, &[96_000])), Speed::Full);
    assert_eq!(speed(&second(&[(1, 2, 16)], 1024, 1)), Speed::High);
    let dac = Fake::hifi();
    dac.set(|s| s.speed = None);
    Rig::new(&dac, Some(1.0)).exact(44_100, 16);
}

#[test]
fn the_rates_of_the_dac_are_learned_for_the_list() {
    let raw = second(&[(1, 2, 16)], 1024, 1);
    let dac = Fake::new(raw, Speed::High, &[44_100, 96_000, 384_000]);
    let mut rig = Rig::new(&dac, None);
    assert!(rig.phone.book.borrow().rates(ID).is_empty());
    rig.exact_volume_check();
    assert_eq!(rig.phone.book.borrow().rates(ID), [44_100, 96_000]);
}

#[test]
fn the_volume_of_each_dac_is_remembered() {
    let mut book = Book::default();
    assert_eq!(book.volume("a", 1.0), Book::FIRST);
    assert_eq!(book.volume("a", 0.1), 0.1, "the app was even lower");
    book.learn("a", vec![44_100]);
    assert_eq!(book.begin("a", 1.0, false), Book::FIRST);
    book.set_volume("a", 0.9);
    assert_eq!(book.begin("a", 1.0, false), 0.9);
    assert_eq!(book.begin("a", 1.0, true), Book::FIRST, "it is louder now");
    book.set_volume("a", 0.9);
    assert_eq!(book.begin("a", 1.0, true), 0.9);
    assert_eq!(book.volume("b", 1.0), Book::FIRST);
    let back: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
    assert_eq!(back, book);
    // A file that someone changed by hand.
    let odd: Book = serde_json::from_str(r#"{"a":{"volume":7},"b":{}}"#).unwrap();
    assert_eq!(
        (odd.volume("a", 1.0), odd.volume("b", 1.0)),
        (1.0, Book::FIRST)
    );
}

#[test]
fn the_list_of_android_is_read() {
    let text = "20b1:3086\t1\t/dev/bus/usb/001/002\tFiiO\tK3\n0d8c:0014\t0\t/dev/bus/usb/001/003\t\nbroken\n";
    let all = Plugged::read(text);
    assert_eq!(all.len(), 2);
    assert_eq!((all[0].id.as_str(), all[0].allowed), (ID, true));
    assert_eq!((all[1].name.as_str(), all[1].allowed), ("DAC USB", false));
    assert_eq!(all[1].path, "/dev/bus/usb/001/003");
    assert!(Plugged::read("").is_empty());
}

#[test]
fn the_kernels_numbers_become_words() {
    assert_eq!(trouble(os(ENODEV)), Trouble::Gone);
    assert_eq!(Trouble::Gone.said(), LOST);
    assert_eq!(trouble(os(16)), Trouble::Busy);
    assert_eq!(trouble(os(13)), Trouble::NotAllowed);
    assert!(
        trouble(os(71))
            .said()
            .ends_with("(a porta USB deu o erro 71)")
    );
}
