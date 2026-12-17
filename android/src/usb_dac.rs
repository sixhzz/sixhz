//! Plays straight to a USB DAC on Android, without the system's mixer: the driver of a DAC, written
//! against the USB Audio Class 1 and 2. A part of [`crate::output`], so that the engine plays to it
//! as it does to any device.
//!
//! Such a DAC does not know the volume of the phone. It gets the app's own, which begins low for
//! each new DAC and is kept apart from the one of the mixer (see [`Book`] and `Shared`).
//!
//! What touches Android is behind [`Usb`] and [`Host`], so that all the rest is tested on the PC
//! with a simulated DAC.

#[path = "usb_desc.rs"]
pub mod desc;
#[path = "usb_flow.rs"]
mod flow;
#[cfg(target_os = "android")]
#[path = "usb_fs.rs"]
pub mod fs;
#[cfg(test)]
#[path = "usb_tests.rs"]
mod tests;

use super::{Converter, Layout, RATES, SignalPath, Stream, choose, khz};
use crate::decode::PcmFormat;
use crate::dsd;

use crate::player::Shared;
use anyhow::Result;
use desc::{Access, Alt, Clock, Descriptors, Function, Range, Speed, Sync};
use flow::{Pacer, Way, Wire};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A request on the control endpoint. Bit 7 of `kind` says that the DAC answers.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Ask {
    pub kind: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Packet {
    pub length: u32,
    /// What really went through, and 0 or the error, once it is done.
    pub actual: u32,
    pub status: i32,
}

/// Some milliseconds of packets for one endpoint, one after the other in `data`.
#[derive(Default, Debug)]
pub struct Transfer {
    pub endpoint: u8,
    pub data: Vec<u8>,
    pub packets: Vec<Packet>,
}

impl Transfer {
    fn prepare(&mut self, endpoint: u8, lengths: impl Iterator<Item = u32>) {
        self.endpoint = endpoint;
        self.packets.clear();
        self.packets.extend(lengths.map(|length| Packet {
            length,
            ..Packet::default()
        }));
    }
}

/// A USB device that was opened, as the kernel shows it to a program.
pub trait Usb {
    fn descriptors(&self) -> io::Result<Vec<u8>>;
    /// Unknown to the kernels of older phones.
    fn speed(&self) -> Option<Speed>;
    fn control(&self, ask: Ask, data: &mut [u8]) -> io::Result<usize>;
    /// Takes an interface from the kernel's driver, and says whether it had one.
    fn take(&self, interface: u8) -> io::Result<bool>;
    fn release(&self, interface: u8);
    /// Lets the kernel's driver have the interface again.
    fn attach(&self, interface: u8);
    fn select(&self, interface: u8, setting: u8) -> io::Result<()>;
    fn submit(&self, transfer: Transfer) -> io::Result<()>;
    /// One transfer that is done, if any.
    fn reap(&self) -> io::Result<Option<Transfer>>;
    /// Stops every transfer. None is left when this returns.
    fn cancel(&self);

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// A DAC that is plugged in.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Plugged {
    pub id: String,
    pub name: String,
    /// Another one each time it is plugged in.
    pub path: String,
    pub allowed: bool,
}

impl Plugged {
    /// The list that `Usb.java` writes: one a line, with its numbers, whether the app may use it,
    /// its path and its name.
    pub fn read(text: &str) -> Vec<Plugged> {
        let one = |line: &str| {
            let mut parts = line.splitn(4, '\t');
            let (ids, allowed, path) = (parts.next()?, parts.next()?, parts.next()?);
            let name = parts.next().map(str::trim).filter(|n| !n.is_empty());
            Some(Plugged {
                id: format!("{}{ids}", super::USB),
                name: name.unwrap_or("DAC USB").into(),
                path: path.into(),
                allowed: allowed == "1",
            })
        };
        text.lines().filter_map(one).collect()
    }
}

/// What Android and the app know about the DACs.
pub trait Host {
    fn plugged(&self, id: &str) -> Option<Plugged>;
    fn open(&self, id: &str) -> Result<Box<dyn Usb>, Trouble>;
    /// The volume remembered for the DAC, or a low one.
    fn volume(&self, id: &str) -> f32;
    /// The volume to begin with. `raised` says that the DAC's own volume was turned up for this.
    fn begin(&self, id: &str, raised: bool) -> f32;
    fn learn(&self, id: &str, rates: Vec<u32>);
}

#[derive(Clone, PartialEq, Debug)]
pub enum Trouble {
    Gone,
    Busy,
    NotAllowed,
    /// It takes the transfers and plays nothing.
    Stuck,
    /// It cannot play this.
    Unfit(String),
    Failed(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::Gone => f.write_str("o DAC foi desconectado"),
            Trouble::Busy => f.write_str("outro app está usando o DAC"),
            Trouble::NotAllowed => f.write_str("falta a permissão para usar o DAC"),
            Trouble::Stuck => f.write_str("o DAC parou de aceitar o som"),
            Trouble::Unfit(text) | Trouble::Failed(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Trouble {}

impl Trouble {
    /// What to tell the listener when the music had to stop.
    pub fn said(&self) -> String {
        match self {
            Trouble::Gone => super::LOST.into(),
            Trouble::Busy => {
                "Outro app está usando o DAC. Feche esse app, ou desconecte e conecte \
                 o DAC de novo. A música foi pausada."
                    .into()
            }
            Trouble::NotAllowed => {
                "O Android ainda não deixou o sixhz usar o DAC. Toque de novo e \
                 responda à pergunta. A música foi pausada."
                    .into()
            }
            other => {
                format!("Não foi possível tocar direto no DAC. A música foi pausada. ({other})")
            }
        }
    }
}

/// What the kernel's number means. The numbers are those of Linux.
fn trouble(error: io::Error) -> Trouble {
    match error.raw_os_error() {
        // No device, or being shut down.
        Some(19 | 108) => Trouble::Gone,
        Some(16) => Trouble::Busy,
        Some(1 | 13) => Trouble::NotAllowed,
        Some(32) => Trouble::Failed("o DAC recusou um pedido (erro 32)".into()),
        Some(28) => Trouble::Failed("falta espaço na porta USB para esse formato (erro 28)".into()),
        Some(110) => Trouble::Failed("o DAC não respondeu a tempo (erro 110)".into()),
        Some(code) => Trouble::Failed(format!("a porta USB deu o erro {code}")),
        None => Trouble::Failed(error.to_string()),
    }
}

/// What is remembered of a DAC, by its id.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    /// The position of the app's volume with this DAC, 0 to 1.
    pub volume: Option<f32>,
    /// Its own volume was found very low or muted, and is turned up while the app plays to it.
    pub raised: bool,
    pub rates: Vec<u32>,
}

/// The DACs that were used before, with the volume of each.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Book(BTreeMap<String, Known>);

impl Book {
    /// Where the volume of a new DAC begins: 42 dB below the top.
    pub const FIRST: f32 = super::FIRST_DIRECT;

    /// The volume for `id`, which for a new DAC is low, or that of the app when it is even lower.
    pub fn volume(&self, id: &str, app: f32) -> f32 {
        match self.0.get(id).and_then(|k| k.volume) {
            Some(v) if v.is_finite() => v.clamp(0.0, 1.0),
            _ => app.clamp(0.0, Book::FIRST),
        }
    }

    pub fn set_volume(&mut self, id: &str, volume: f32) {
        self.0.entry(id.into()).or_default().volume = Some(volume.clamp(0.0, 1.0));
    }

    /// The DAC is about to play. If it is louder now than when its volume was chosen, that volume
    /// no longer holds.
    pub fn begin(&mut self, id: &str, app: f32, raised: bool) -> f32 {
        let mut volume = self.volume(id, app);
        let known = self.0.entry(id.into()).or_default();
        if raised && !known.raised {
            known.raised = true;
            volume = volume.min(Book::FIRST);
        }
        known.volume = Some(volume);
        volume
    }

    pub fn learn(&mut self, id: &str, rates: Vec<u32>) {
        self.0.entry(id.into()).or_default().rates = rates;
    }

    pub fn rates(&self, id: &str) -> Vec<u32> {
        self.0.get(id).map(|k| k.rates.clone()).unwrap_or_default()
    }
}

const CUR: u8 = 0x01;
const RANGE: u8 = 0x02;
/// Class 1 reads with other requests.
const GET_CUR: u8 = 0x81;
const GET_MIN: u8 = 0x82;
const GET_MAX: u8 = 0x83;

/// A clock a stream can follow, and the rates it gives.
struct Source {
    clock: Clock,
    /// Unknown when the DAC does not say: then the rates are tried.
    ranges: Option<Vec<Range>>,
    /// What multipliers make of the clock.
    ratio: (u32, u32),
}

impl Source {
    /// The rate of the clock itself for the stream to run at `rate`.
    fn own(&self, rate: u32) -> Option<u32> {
        let (up, down) = (u64::from(self.ratio.0), u64::from(self.ratio.1));
        let whole = u64::from(rate) * down;
        (whole.is_multiple_of(up)).then(|| u32::try_from(whole / up).ok())?
    }

    fn gives(&self, rate: u32) -> bool {
        let own = self.own(rate);
        let has = |all: &Vec<Range>| own.is_some_and(|rate| all.iter().any(|r| r.has(rate)));
        self.ranges.as_ref().map_or(own.is_some(), has)
    }
}

/// The function and the terminal where the sound enters, and the clocks it can follow there.
type Sources = (usize, u8, Rc<Vec<Source>>);

/// A DAC taken from Android. It goes back when this is dropped, in whatever way that happens.
pub struct Dac {
    usb: Box<dyn Usb>,
    found: Descriptors,
    speed: Speed,
    /// Interfaces that were taken, and whether the kernel's driver had them.
    taken: RefCell<Vec<(u8, bool)>>,
    /// Asked once for each way in.
    sources: RefCell<Vec<Sources>>,
    /// Interface, alternate setting and rate it is set to.
    tuned: Cell<Option<(u8, u8, u32)>>,
    /// Requests that bring the DAC's own volume back to how it was.
    before: RefCell<Vec<(Ask, Vec<u8>)>>,
    /// Its own volume was seen to, and turned up.
    raised: Cell<Option<bool>>,
    gone: Cell<bool>,
}

impl Dac {
    /// How long a DAC may take to settle on another rate, and to say that its clock is steady.
    const SETTLE: Duration = Duration::from_millis(50);
    const STEADY: u32 = 10;
    /// Below its top by this much, in 1/256 dB, the DAC's own volume counts as left very low.
    const VERY_LOW: i32 = 20 * 256;

    pub fn open(usb: Box<dyn Usb>) -> Result<Rc<Dac>, Trouble> {
        let raw = usb.descriptors().map_err(trouble)?;
        let mut active = [0];
        let ask = Ask {
            kind: 0x80,
            request: 0x08,
            value: 0,
            index: 0,
        };
        let active = (usb.control(ask, &mut active).ok())
            .filter(|&n| n == 1)
            .map(|_| active[0]);
        let found = desc::parse(&raw, active);
        if found.alts.is_empty() {
            let text = "esse DAC não tem uma saída que o sixhz conheça";
            return Err(Trouble::Unfit(text.into()));
        }
        let speed = usb.speed().unwrap_or_else(|| guess(&found));
        let dac = Dac {
            usb,
            speed,
            taken: RefCell::default(),
            sources: RefCell::default(),
            tuned: Cell::new(None),
            before: RefCell::default(),
            raised: Cell::new(None),
            gone: Cell::new(false),
            found,
        };
        // All of them: Android's driver holds the whole audio part or none of it. Dropping the DAC
        // gives back those already taken.
        for &interface in &dac.found.interfaces {
            let had = dac.usb.take(interface).map_err(trouble)?;
            dac.taken.borrow_mut().push((interface, had));
        }
        Ok(Rc::new(dac))
    }

    /// What an error means, remembering that the DAC went away.
    fn trouble(&self, error: io::Error) -> Trouble {
        let trouble = trouble(error);
        if trouble == Trouble::Gone {
            self.gone.set(true);
        }
        trouble
    }

    fn function(&self, alt: &Alt) -> &Function {
        &self.found.functions[alt.function]
    }

    /// Asks twice: some DACs refuse the first request after a change.
    fn control(&self, ask: Ask, data: &mut [u8]) -> Result<usize, Trouble> {
        let first = self.usb.control(ask, data);
        let done = first.or_else(|_| {
            self.usb.sleep(Duration::from_millis(5));
            self.usb.control(ask, data)
        });
        done.map_err(|e| self.trouble(e))
    }

    /// Reads exactly `N` bytes from a unit or clock of the control interface.
    fn read<const N: usize>(
        &self,
        f: &Function,
        request: u8,
        value: u16,
        id: u8,
    ) -> Option<[u8; N]> {
        let mut data = [0; N];
        let ask = Ask {
            kind: 0xA1,
            request,
            value,
            index: u16::from(id) << 8 | u16::from(f.control),
        };
        (self.control(ask, &mut data).ok()? == N).then_some(data)
    }

    fn write(&self, f: &Function, value: u16, id: u8, data: &[u8]) -> Result<(), Trouble> {
        self.control(setting(f, value, id), &mut data.to_vec())?;
        Ok(())
    }

    /// The clocks a class 2 stream can follow, the one in use first.
    fn sources(&self, alt: &Alt) -> Rc<Vec<Source>> {
        let key = (alt.function, alt.link);
        let known = self
            .sources
            .borrow()
            .iter()
            .find(|s| (s.0, s.1) == key)
            .map(|s| s.2.clone());
        if let Some(known) = known {
            return known;
        }
        let f = self.function(alt);
        let mut all: Vec<(bool, Source)> = f
            .clocks(alt.link)
            .into_iter()
            .filter_map(|clock| {
                let mut in_use = true;
                for &(selector, pin, can) in &clock.picks {
                    let now = self.read::<1>(f, CUR, 0x0100, selector).map(|p| p[0]);
                    in_use &= now == Some(pin);
                    if now.is_some_and(|now| now != pin) && !can {
                        return None;
                    }
                }
                let ratio = clock.multipliers.iter().try_fold((1, 1), |ratio, &id| {
                    let part = |control: u16| {
                        let part = self.read::<2>(f, CUR, control << 8, id)?;
                        Some(u32::from(u16::from_le_bytes(part))).filter(|&n| n > 0)
                    };
                    let (up, down) = (part(1)?, part(2)?);
                    Some((
                        u32::checked_mul(ratio.0, up)?,
                        u32::checked_mul(ratio.1, down)?,
                    ))
                })?;
                let ranges = self.ranges(f, &clock);
                Some((
                    in_use,
                    Source {
                        clock,
                        ranges,
                        ratio,
                    },
                ))
            })
            .collect();
        all.sort_by_key(|s| !s.0);
        let all = Rc::new(all.into_iter().map(|s| s.1).collect::<Vec<_>>());
        self.sources.borrow_mut().push((key.0, key.1, all.clone()));
        all
    }

    fn ranges(&self, f: &Function, clock: &Clock) -> Option<Vec<Range>> {
        let now = || {
            let now = self.clock_rate(f, clock.id)?;
            let (min, max, step) = (now, now, 0);
            Some(vec![Range { min, max, step }])
        };
        // One that cannot be set plays at the rate it has, whatever it lists.
        if clock.rate != Access::Write
            && let Some(now) = now()
        {
            return Some(now);
        }
        let count = u16::from_le_bytes(self.read::<2>(f, RANGE, 0x0100, clock.id)?);
        let mut data = vec![0; 2 + 12 * usize::from(count.min(256))];
        let ask = Ask {
            kind: 0xA1,
            request: RANGE,
            value: 0x0100,
            index: u16::from(clock.id) << 8 | u16::from(f.control),
        };
        let got = self.control(ask, &mut data).ok()?;
        let all = desc::ranges(&data[..got.min(data.len())]);
        (!all.is_empty()).then_some(all)
    }

    fn clock_rate(&self, f: &Function, id: u8) -> Option<u32> {
        let rate = u32::from_le_bytes(self.read::<4>(f, CUR, 0x0100, id)?);
        (rate > 0).then_some(rate)
    }

    /// The setting for samples of `valid` bits stored in `store`, at `rate`. `raw` is for DSD as
    /// it is.
    fn alt(&self, store: u32, valid: u32, channels: u16, rate: u32, raw: bool) -> Option<&Alt> {
        // A mono file goes out twice, so that it is heard on both sides whatever the DAC does.
        if channels < 2 {
            return None;
        }
        // An odd depth is found under the one above it, which loses nothing it could keep.
        let deep = |bits| match valid {
            16 => bits == 16,
            24 => bits <= 24,
            _ => bits > 24,
        };
        let frame = store / 8 * u32::from(channels);
        (self.found.alts.iter())
            .filter(|a| u16::from(a.channels) == channels && a.raw == raw)
            .filter(|a| a.store == store && deep(a.bits))
            .filter(|a| {
                let most = a.data.capacity(self.speed) / frame;
                Pacer::fits(rate, self.speed, a.data.shift(), most)
            })
            .filter(|a| {
                if self.function(a).second {
                    self.sources(a).iter().any(|s| s.gives(rate))
                } else {
                    a.rates.iter().any(|r| r.has(rate))
                }
            })
            .min_by_key(|a| (a.bits != valid, a.data.sync != Sync::Async))
    }

    /// The rates among those the app offers that some setting takes.
    pub fn rates(&self) -> Vec<u32> {
        let layouts = [(16, 16), (24, 24), (32, 24), (32, 32)];
        let takes = |rate| (layouts.iter()).any(|&(s, v)| self.alt(s, v, 2, rate, false).is_some());
        RATES.into_iter().filter(|&rate| takes(rate)).collect()
    }

    /// Sets the DAC to one of `rates` that fits the file best, and says how the samples go.
    fn set_up(&self, format: PcmFormat, wide: bool, rates: &[u32]) -> Result<(Alt, u32), Trouble> {
        let mut left = rates.to_vec();
        let mut refused = None;
        let native = format.dsd == Some(dsd::Way::Native);
        loop {
            let found = choose(format, wide, &left, |store, valid, channels, rate| {
                self.alt(store, valid, channels, rate, native)
            });
            let Some((_, _, _, rate, alt)) = found else {
                let text = format!(
                    "o DAC não aceita {} kHz com {} canais",
                    khz(format.rate),
                    format.channels
                );
                return Err(refused.unwrap_or(Trouble::Unfit(text)));
            };
            match self.tune(alt, rate) {
                Ok(()) => return Ok((alt.clone(), rate)),
                Err(Trouble::Gone) => return Err(Trouble::Gone),
                Err(e) => {
                    crate::log::write(&format!("the DAC refused {rate} Hz: {e:?}"));
                    left.retain(|&r| r != rate);
                    refused = Some(e);
                }
            }
        }
    }

    /// Class 2 wants the rate before the setting, and class 1 after it.
    fn tune(&self, alt: &Alt, rate: u32) -> Result<(), Trouble> {
        let to = (alt.interface, alt.setting, rate);
        if self.tuned.get() == Some(to) {
            return Ok(());
        }
        self.rest()?;
        let second = self.function(alt).second;
        if second {
            self.select(alt.interface, 0)?;
            self.set_clock(alt, rate)?;
        }
        // Set before it is done, so that a failure after this is also undone.
        self.tuned.set(Some((alt.interface, alt.setting, 0)));
        self.select(alt.interface, alt.setting)?;
        if !second && alt.data.rate_control {
            self.set_endpoint(alt, rate)?;
        }
        self.usb.sleep(Dac::SETTLE);
        self.tuned.set(Some(to));
        Ok(())
    }

    /// The setting without sound, which is what a DAC that plays nothing should have.
    fn rest(&self) -> Result<(), Trouble> {
        match self.tuned.take() {
            Some((interface, _, _)) => self.select(interface, 0),
            None => Ok(()),
        }
    }

    fn select(&self, interface: u8, setting: u8) -> Result<(), Trouble> {
        (self.usb.select(interface, setting)).map_err(|e| self.trouble(e))
    }

    fn set_clock(&self, alt: &Alt, rate: u32) -> Result<(), Trouble> {
        let f = self.function(alt);
        let sources = self.sources(alt);
        let refused = || Trouble::Unfit(format!("o DAC não mudou para {} kHz", khz(rate)));
        let source = sources.iter().find(|s| s.gives(rate)).ok_or_else(refused)?;
        for &(selector, pin, can) in &source.clock.picks {
            let now = self.read::<1>(f, CUR, 0x0100, selector).map(|p| p[0]);
            if now != Some(pin) && can {
                self.write(f, 0x0100, selector, &[pin])?;
            }
        }
        let id = source.clock.id;
        let own = source.own(rate).ok_or_else(refused)?;
        let mut now = self.clock_rate(f, id);
        if now.is_none_or(|now| !close(now, own)) && source.clock.rate == Access::Write {
            for _ in 0..2 {
                self.write(f, 0x0100, id, &own.to_le_bytes())?;
                self.usb.sleep(Dac::SETTLE);
                now = self.clock_rate(f, id);
                if now.is_none_or(|now| close(now, own)) {
                    break;
                }
            }
        }
        // An answer that is none of its rates is a DAC that cannot say it, not one that refused.
        let honest = |now: u32| (source.ranges.iter().flatten()).any(|r| r.has(now));
        match now {
            Some(now) if !close(now, own) && (source.ranges.is_none() || honest(now)) => {
                return Err(refused());
            }
            Some(now) if !close(now, own) => {
                crate::log::write(&format!("the DAC says {now} Hz after {own} were set"));
            }
            _ => {}
        }
        if source.clock.valid {
            let steady = || self.read::<1>(f, CUR, 0x0200, id).is_none_or(|v| v[0] != 0);
            let waited = (0..Dac::STEADY).any(|_| {
                let done = steady();
                if !done {
                    self.usb.sleep(Dac::SETTLE);
                }
                done
            });
            if !waited {
                // Some only lock once sound arrives. The others play silence, which harms nobody.
                crate::log::write("the clock of the DAC does not say that it is steady");
            }
        }
        Ok(())
    }

    fn set_endpoint(&self, alt: &Alt, rate: u32) -> Result<(), Trouble> {
        let ask = |kind, request| Ask {
            kind,
            request,
            value: 0x0100,
            index: alt.data.address.into(),
        };
        let only = alt.rates.iter().all(|r| r.min == rate && r.max == rate);
        for _ in 0..2 {
            let mut data = rate.to_le_bytes();
            match self.control(ask(0x22, CUR), &mut data[..3]) {
                Err(Trouble::Gone) => return Err(Trouble::Gone),
                // With a single rate there is nothing to set.
                Err(_) if only => return Ok(()),
                done => done?,
            };
            let mut now = [0; 4];
            let read = self.usb.control(ask(0xA2, GET_CUR), &mut now[..3]);
            let now = u32::from_le_bytes(now);
            // Many cannot say it, or say nonsense. Another of its own rates is to be believed.
            let other =
                matches!(read, Ok(3)) && !close(now, rate) && alt.rates.iter().any(|r| r.has(now));
            if !other {
                return Ok(());
            }
            self.usb.sleep(Dac::SETTLE);
        }
        Err(Trouble::Unfit(format!(
            "o DAC não mudou para {} kHz",
            khz(rate)
        )))
    }

    /// Sees to the DAC's own volume: unmutes it, and turns it up to its top, never above 0 dB, if
    /// it was left very low. What was changed is put back when the DAC goes back to Android, where
    /// it would otherwise play louder than before. True when it is louder than it was.
    fn see_to_volume(&self) -> bool {
        if let Some(raised) = self.raised.get() {
            return raised;
        }
        // Every unit that some setting goes through, once.
        let mut units = Vec::new();
        for alt in &self.found.alts {
            let f = self.function(alt);
            for (id, channels) in f.features(alt.link) {
                if !units
                    .iter()
                    .any(|u: &(&Function, _, _)| u.0.control == f.control && u.1 == id)
                {
                    units.push((f, id, channels));
                }
            }
        }
        let mut raised = false;
        for (f, id, channels) in units {
            for (channel, &(mute, volume)) in (0..=255u16).zip(channels) {
                if volume == Access::Write {
                    raised |= self.turn_up(f, id, channel);
                }
                let read = if f.second { CUR } else { GET_CUR };
                if mute == Access::Write
                    && let Some([1]) = self.read(f, read, 0x0100 | channel, id)
                    && self.write(f, 0x0100 | channel, id, &[0]).is_ok()
                {
                    let back = setting(f, 0x0100 | channel, id);
                    self.before.borrow_mut().push((back, vec![1]));
                    raised = true;
                }
            }
        }
        self.raised.set(Some(raised));
        raised
    }

    fn turn_up(&self, f: &Function, id: u8, channel: u16) -> bool {
        let value = 0x0200 | channel;
        let one = |request| {
            self.read::<2>(f, request, value, id)
                .map(i16::from_le_bytes)
        };
        let (now, range) = if f.second {
            // A count, then lowest, highest and step.
            let range = self.read::<8>(f, RANGE, value, id).map(|r| {
                let at = |i| i16::from_le_bytes([r[i], r[i + 1]]);
                (at(2), at(4))
            });
            (one(CUR), range)
        } else {
            (one(GET_CUR), one(GET_MIN).zip(one(GET_MAX)))
        };
        let (Some(now), Some((min, max))) = (now, range) else {
            return false;
        };
        let top = max.min(0);
        if min >= max || top < min {
            return false;
        }
        let low = i32::from(now) < i32::from(top) - Dac::VERY_LOW;
        // Above 0 dB it would cut the loudest parts.
        if !(low || now > 0) || self.write(f, value, id, &top.to_le_bytes()).is_err() {
            return false;
        }
        let back = (setting(f, value, id), now.to_le_bytes().to_vec());
        self.before.borrow_mut().push(back);
        low
    }
}

/// The request that sets a control of a unit or clock.
fn setting(f: &Function, value: u16, id: u8) -> Ask {
    Ask {
        kind: 0x21,
        request: CUR,
        value,
        index: u16::from(id) << 8 | u16::from(f.control),
    }
}

/// The same rate, for a clock that measures itself.
fn close(a: u32, b: u32) -> bool {
    a.abs_diff(b) <= b / 1000
}

/// The speed of a DAC that the kernel does not tell: only a faster one can have formats that do
/// not fit in a packet a millisecond.
fn guess(d: &Descriptors) -> Speed {
    let slow = |a: &Alt| {
        let most = a.data.capacity(Speed::Full) / (a.store / 8 * u32::from(a.channels));
        let top = a.rates.iter().map(|r| r.max).max().unwrap_or(u32::MAX / 2);
        Pacer::fits(top, Speed::Full, a.data.shift(), most)
    };
    if d.usb < 0x0200 || d.alts.iter().all(slow) {
        Speed::Full
    } else {
        Speed::High
    }
}

impl Drop for Dac {
    fn drop(&mut self) {
        self.usb.cancel();
        let _ = self.rest();
        for (ask, mut data) in self.before.take().into_iter().rev() {
            let _ = self.usb.control(ask, &mut data);
        }
        let taken = self.taken.take();
        // The driver looks at all the interfaces once it gets the first one, so all are free by
        // then.
        for &(interface, _) in &taken {
            self.usb.release(interface);
        }
        for &(interface, had) in &taken {
            if had {
                self.usb.attach(interface);
            }
        }
    }
}

/// The DACs driven directly, as the engine sees devices.
pub struct Direct {
    shared: Arc<Shared>,
    host: Box<dyn Host>,
    /// Kept from one stream to the next, and let go when nothing plays.
    held: RefCell<Option<(Plugged, Rc<Dac>)>>,
    /// The kernel said that it went away, which Android may take a moment to notice.
    gone: RefCell<String>,
}

impl Direct {
    pub fn new(shared: Arc<Shared>, host: Box<dyn Host>) -> Direct {
        Direct {
            shared,
            host,
            held: RefCell::default(),
            gone: RefCell::default(),
        }
    }

    /// True while the DAC is there and the app may use it.
    pub fn is_active(&self, id: &str) -> bool {
        let there = self.host.plugged(id);
        there.is_some_and(|p| p.allowed && p.path != *self.gone.borrow())
    }

    /// Sets the volume of the DAC that is about to be opened.
    pub fn ready(&self, id: &str) {
        self.shared.set_direct_volume(self.host.volume(id));
    }

    /// Gives the DAC back to Android.
    pub fn rest(&self) {
        if let Some((at, dac)) = self.held.take()
            && dac.gone.get()
        {
            self.gone.replace(at.path);
        }
    }

    pub(super) fn open(
        &self,
        id: &str,
        format: PcmFormat,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath)> {
        let done = self.begin(id, format, wide, rates);
        if done.is_err() {
            self.rest();
        }
        Ok(done?)
    }

    fn begin(
        &self,
        id: &str,
        format: PcmFormat,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath), Trouble> {
        let at = self.host.plugged(id).ok_or(Trouble::Gone)?;
        if !at.allowed {
            return Err(Trouble::NotAllowed);
        }
        if self
            .held
            .borrow()
            .as_ref()
            .is_none_or(|h| h.0.path != at.path)
        {
            // The old one goes back first.
            self.rest();
            let dac = Dac::open(self.host.open(id)?)?;
            self.host.learn(id, dac.rates());
            self.held.replace(Some((at.clone(), dac)));
        }
        let held = self.held.borrow();
        let dac = &held.as_ref().ok_or(Trouble::Gone)?.1;
        // The volume is known before the first sample goes out.
        let raised = dac.see_to_volume();
        self.shared.set_direct_volume(self.host.begin(id, raised));
        let wide = wide || self.shared.direct_gain() != 1.0;
        let (alt, rate) = dac.set_up(format, wide, rates)?;
        crate::log::write(&format!(
            "direct to {} ({id}): {rate} Hz, {} bits in {}, {:?}, {:?}, feedback {}",
            at.name,
            alt.bits,
            alt.store,
            dac.speed,
            alt.data.sync,
            alt.feedback.is_some()
        ));
        let layout = Layout::Int {
            store: alt.store,
            valid: alt.bits,
        };
        let channels = u16::from(alt.channels);
        let converter = Converter::new(layout, format, rate, channels);
        let frame_bytes = usize::from(channels) * layout.bytes();
        let silence = match format.dsd.filter(|_| format.is_raw()) {
            Some(way) => {
                let (mut samples, mut bytes) = (Vec::new(), Vec::new());
                dsd::silence(way, 2, channels.into(), &mut false, &mut samples);
                converter.raw(&samples, way, &mut bytes);
                bytes
            }
            None => vec![0; 2 * frame_bytes],
        };
        let way = Way {
            data: alt.data,
            feedback: alt.feedback,
            speed: dac.speed,
            rate,
            frame_bytes,
            silence,
        };
        let stream = Stream {
            port: Box::new(Wire::new(dac.clone(), way)),
            format,
            rate,
            resampler: None,
            converter,
            exclusive: true,
            fallback: false,
            wide: false,
            started: false,
        };
        let path = SignalPath {
            device: at.name,
            source: format,
            exclusive: true,
            out_bits: alt.bits,
            out_rate: rate,
            out_channels: channels,
            fallback: None,
        };
        Ok((stream, path))
    }
}
