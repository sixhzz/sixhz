//! Reads what a USB DAC says about itself: the descriptors of the USB Audio Class 1 and 2. They come
//! from a device anyone could have made, so every length is checked and nothing here can panic.

/// How fast the DAC is connected. Audio goes out 1000 times a second at full speed and up to 8000
/// times at the higher ones.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Speed {
    Full,
    High,
    Super,
}

impl Speed {
    /// Frames or microframes a second.
    pub fn ticks(self) -> u32 {
        match self {
            Speed::Full => 1000,
            Speed::High | Speed::Super => 8000,
        }
    }
}

/// Whose clock the DAC follows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sync {
    /// Its own, and it says how much it wants.
    Async,
    /// Ours: it adjusts to what it gets.
    Adaptive,
    /// The one of the bus.
    Bus,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Endpoint {
    pub address: u8,
    pub sync: Sync,
    /// `wMaxPacketSize` as it is, with the extra transactions of high bandwidth in bits 11 and 12.
    size: u16,
    /// Bytes per service interval, which only super speed says.
    burst: Option<u16>,
    interval: u8,
    /// The rate is set on the endpoint, as the class 1 does.
    pub rate_control: bool,
}

impl Endpoint {
    /// The most bytes one packet may have.
    pub fn capacity(&self, speed: Speed) -> u32 {
        let one = u32::from(self.size & 0x7FF);
        match (speed, self.burst) {
            (Speed::Full, _) => one,
            (Speed::Super, Some(burst)) if burst > 0 => u32::from(burst),
            _ => one * (1 + u32::from(self.size >> 11 & 3).min(2)),
        }
    }

    /// A packet goes every `1 << shift` ticks.
    pub fn shift(&self) -> u32 {
        u32::from(self.interval.clamp(1, 16)) - 1
    }
}

/// The rates a class 1 DAC lists in an alternate setting, or a class 2 clock when asked.
#[derive(Clone, PartialEq, Debug)]
pub struct Range {
    pub min: u32,
    pub max: u32,
    pub step: u32,
}

impl Range {
    pub fn has(&self, rate: u32) -> bool {
        if rate == self.min || rate == self.max {
            return true;
        }
        self.step > 0
            && rate > self.min
            && rate < self.max
            && (rate - self.min).is_multiple_of(self.step)
    }
}

/// One way to send sound to the DAC.
#[derive(Clone, PartialEq, Debug)]
pub struct Alt {
    /// Which of [`Descriptors::functions`] it belongs to.
    pub function: usize,
    pub interface: u8,
    pub setting: u8,
    pub channels: u8,
    /// Bits each sample takes, and how many of them count.
    pub store: u32,
    pub bits: u32,
    /// For DSD as it is, in words of 32 bits, and not for PCM.
    pub raw: bool,
    /// The terminal where the sound enters the DAC.
    pub link: u8,
    /// Empty for class 2, whose clock knows them.
    pub rates: Vec<Range>,
    pub data: Endpoint,
    pub feedback: Option<Endpoint>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Access {
    None,
    Read,
    Write,
}

impl Access {
    /// Two bits of a class 2 descriptor.
    fn of(bits: u32) -> Access {
        match bits & 3 {
            1 => Access::Read,
            3 => Access::Write,
            _ => Access::None,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    /// Where sound enters; class 2 says which clock it follows.
    Input {
        clock: u8,
    },
    /// Mute and volume, for all channels together and then for each.
    Feature(Vec<(Access, Access)>),
    /// The rate, and whether it says that it is steady.
    Clock {
        rate: Access,
        valid: bool,
    },
    ClockSelector(Access),
    ClockMultiplier,
    Other,
}

#[derive(Clone, PartialEq, Debug)]
struct Unit {
    id: u8,
    sources: Vec<u8>,
    kind: Kind,
}

/// The clock a stream may follow, and what to do to get it.
#[derive(Clone, PartialEq, Debug)]
pub struct Clock {
    pub id: u8,
    pub rate: Access,
    pub valid: bool,
    /// Selector, the pin that leads here counted from 1, and whether it can be set.
    pub picks: Vec<(u8, u8, bool)>,
    pub multipliers: Vec<u8>,
}

/// One audio function, with its control interface. A DAC nearly always has only one.
#[derive(Clone, PartialEq, Debug)]
pub struct Function {
    pub control: u8,
    /// Class 2, against class 1.
    pub second: bool,
    units: Vec<Unit>,
}

impl Function {
    fn unit(&self, id: u8) -> Option<&Unit> {
        self.units.iter().find(|u| u.id == id)
    }

    /// The clocks that can lead the stream entering at `link`.
    pub fn clocks(&self, link: u8) -> Vec<Clock> {
        let mut found = Vec::new();
        let Some(Kind::Input { clock }) = self.unit(link).map(|u| &u.kind) else {
            return found;
        };
        // Selectors may point at each other in a broken DAC: each unit is visited once.
        let mut seen = [false; 256];
        let mut left = vec![(*clock, Vec::new(), Vec::new())];
        while let Some((id, picks, multipliers)) = left.pop() {
            if std::mem::replace(&mut seen[usize::from(id)], true) {
                continue;
            }
            let Some(unit) = self.unit(id) else {
                continue;
            };
            match &unit.kind {
                Kind::Clock { rate, valid } => found.push(Clock {
                    id,
                    rate: *rate,
                    valid: *valid,
                    picks,
                    multipliers,
                }),
                Kind::ClockSelector(access) => {
                    // The last one goes in first, so that they come out in order.
                    for (pin, &source) in (1..=255u8).zip(&unit.sources).rev() {
                        let mut picks = picks.clone();
                        picks.push((id, pin, *access == Access::Write));
                        left.push((source, picks, multipliers.clone()));
                    }
                }
                Kind::ClockMultiplier => {
                    let mut multipliers = multipliers;
                    multipliers.push(id);
                    left.extend(
                        unit.sources
                            .iter()
                            .map(|&s| (s, picks.clone(), multipliers.clone())),
                    );
                }
                _ => {}
            }
        }
        found
    }

    /// The feature units the sound entering at `link` goes through, with what each channel of
    /// them can do to the mute and the volume. Channel 0 stands for all.
    pub fn features(&self, link: u8) -> Vec<(u8, &[(Access, Access)])> {
        let mut after = [false; 256];
        after[usize::from(link)] = true;
        loop {
            let mut grew = false;
            for unit in &self.units {
                let reached = unit.sources.iter().any(|&s| after[usize::from(s)]);
                if reached && !std::mem::replace(&mut after[usize::from(unit.id)], true) {
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let feature = |u: &'_ Unit| after[usize::from(u.id)] && matches!(u.kind, Kind::Feature(_));
        (self.units.iter().filter(|&u| feature(u)))
            .filter_map(|u| match &u.kind {
                Kind::Feature(controls) => Some((u.id, controls.as_slice())),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Descriptors {
    /// The USB version, as 0x0200.
    pub usb: u16,
    pub functions: Vec<Function>,
    pub alts: Vec<Alt>,
    /// Every audio interface: the control ones first. The kernel's driver holds them together.
    pub interfaces: Vec<u8>,
}

const DEVICE: u8 = 0x01;
const CONFIGURATION: u8 = 0x02;
const INTERFACE: u8 = 0x04;
const ENDPOINT: u8 = 0x05;
const COMPANION: u8 = 0x30;
const CLASS_INTERFACE: u8 = 0x24;
const CLASS_ENDPOINT: u8 = 0x25;

const AUDIO: u8 = 1;
const CONTROL: u8 = 1;
const STREAMING: u8 = 2;

/// The descriptors in `bytes`, each with its length and type. Ends at the first broken one.
fn each(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut left = bytes;
    std::iter::from_fn(move || {
        let len = usize::from(*left.first()?);
        if len < 2 || len > left.len() {
            return None;
        }
        let (one, rest) = left.split_at(len);
        left = rest;
        Some(one)
    })
}

fn byte(d: &[u8], at: usize) -> u8 {
    d.get(at).copied().unwrap_or(0)
}

/// A number of `bytes` bytes, the lowest first.
fn number(d: &[u8], at: usize, bytes: usize) -> u32 {
    (0..bytes.min(4)).fold(0, |n, i| n | u32::from(byte(d, at + i)) << (8 * i))
}

/// Part of a descriptor that may be shorter than it says.
fn list(d: &[u8], at: usize, count: usize) -> Vec<u8> {
    d.iter().skip(at).take(count).copied().collect()
}

/// An alternate setting while its descriptors are read.
#[derive(Default)]
struct Open {
    function: usize,
    second: bool,
    interface: u8,
    setting: u8,
    link: u8,
    channels: u8,
    pcm: bool,
    raw: bool,
    store: u32,
    bits: u32,
    rates: Vec<Range>,
    endpoints: Vec<(Endpoint, u8, u8)>,
}

impl Open {
    fn general(&mut self, d: &[u8]) {
        self.link = byte(d, 3);
        if self.second {
            // Bit 0 of the formats is PCM, and the last one raw data, which is how DSD goes.
            let formats = number(d, 6, 4);
            self.pcm = byte(d, 5) == 1 && formats & 1 != 0;
            self.raw = byte(d, 5) == 1 && !self.pcm && formats >> 31 != 0;
            self.channels = byte(d, 10);
        } else {
            self.pcm = number(d, 5, 2) == 1;
        }
    }

    fn format(&mut self, d: &[u8]) {
        if byte(d, 3) != 1 {
            (self.pcm, self.raw) = (false, false);
            return;
        }
        let at = if self.second { 4 } else { 5 };
        self.store = u32::from(byte(d, at)) * 8;
        self.bits = u32::from(byte(d, at + 1)).min(self.store);
        if self.second {
            return;
        }
        self.channels = byte(d, 4);
        let rate = |i: usize| number(d, 8 + 3 * i, 3);
        self.rates = match usize::from(byte(d, 7)) {
            0 if d.len() >= 14 => vec![Range {
                min: rate(0),
                max: rate(1).max(rate(0)),
                step: 1,
            }],
            n => (0..n.min(d.len().saturating_sub(8) / 3))
                .map(|i| Range {
                    min: rate(i),
                    max: rate(i),
                    step: 0,
                })
                .collect(),
        };
    }

    fn endpoint(&mut self, d: &[u8]) {
        let attributes = byte(d, 3);
        // Only the isochronous ones carry sound.
        if attributes & 3 != 1 || d.len() < 7 {
            return;
        }
        let sync = match attributes >> 2 & 3 {
            1 => Sync::Async,
            2 => Sync::Adaptive,
            _ => Sync::Bus,
        };
        let one = Endpoint {
            address: byte(d, 2),
            sync,
            size: number(d, 4, 2) as u16,
            burst: None,
            interval: byte(d, 6),
            rate_control: false,
        };
        // The usage, then the address of the feedback that class 1 gives.
        self.endpoints.push((one, attributes >> 4 & 3, byte(d, 8)));
    }

    /// The way to play this describes, unless it is a microphone, silence or not plain PCM.
    fn close(self) -> Option<Alt> {
        let out = |e: &&(Endpoint, u8, u8)| e.0.address & 0x80 == 0;
        let &(data, _, partner) = self.endpoints.iter().find(out)?;
        let whole = match self.raw {
            true => self.store == 32,
            false => self.pcm && matches!(self.store, 16 | 24 | 32) && self.bits >= 16,
        };
        if !whole || self.channels == 0 || data.size & 0x7FF == 0 {
            return None;
        }
        // An input next to it that says it is feedback, or that the output names. One that only
        // carries recorded sound, from which the rate could be guessed, is not used.
        let feedback = (self.endpoints.iter())
            .filter(|e| e.0.address & 0x80 != 0)
            .find(|e| e.1 == 1 || (e.1 == 0 && (partner == e.0.address || partner == 0)))
            .map(|e| e.0);
        Some(Alt {
            function: self.function,
            interface: self.interface,
            setting: self.setting,
            channels: self.channels,
            store: self.store,
            bits: if self.raw { 32 } else { self.bits },
            raw: self.raw,
            link: self.link,
            rates: self.rates,
            data,
            feedback: feedback.filter(|_| data.sync == Sync::Async),
        })
    }
}

/// A unit of the control interface, or nothing when it is of no use here.
fn unit(d: &[u8], second: bool) -> Option<Unit> {
    let some = |id, sources: Vec<u8>, kind| Some(Unit { id, sources, kind });
    let id = byte(d, 3);
    match (byte(d, 2), second) {
        (0x02, _) => {
            let clock = if second { byte(d, 7) } else { 0 };
            some(id, Vec::new(), Kind::Input { clock })
        }
        (0x03, _) => some(id, vec![byte(d, 7)], Kind::Other),
        // Mixer and selector.
        (0x04 | 0x05, _) => some(id, list(d, 5, usize::from(byte(d, 4))), Kind::Other),
        (0x06, false) => {
            let size = usize::from(byte(d, 5));
            if size == 0 {
                return None;
            }
            let can = |bits: u32, bit: u32| match bits >> bit & 1 {
                1 => Access::Write,
                _ => Access::None,
            };
            // The last byte is the name.
            let channels = d.len().saturating_sub(7) / size;
            let controls = (0..channels)
                .map(|i| byte(d, 6 + i * size).into())
                .map(|bits: u32| (can(bits, 0), can(bits, 1)))
                .collect();
            some(id, vec![byte(d, 4)], Kind::Feature(controls))
        }
        (0x06, true) => {
            let channels = d.len().saturating_sub(6) / 4;
            let controls = (0..channels)
                .map(|i| number(d, 5 + 4 * i, 4))
                .map(|bits| (Access::of(bits), Access::of(bits >> 2)))
                .collect();
            some(id, vec![byte(d, 4)], Kind::Feature(controls))
        }
        // Effect.
        (0x07, true) => some(id, vec![byte(d, 6)], Kind::Other),
        // Processing and extension.
        (0x07 | 0x08, false) | (0x08 | 0x09, true) => {
            some(id, list(d, 7, usize::from(byte(d, 6))), Kind::Other)
        }
        (0x0A, true) => {
            let controls = u32::from(byte(d, 5));
            let kind = Kind::Clock {
                rate: Access::of(controls),
                valid: Access::of(controls >> 2) != Access::None,
            };
            some(id, Vec::new(), kind)
        }
        (0x0B, true) => {
            let pins = usize::from(byte(d, 4));
            let access = Access::of(byte(d, 5 + pins).into());
            some(id, list(d, 5, pins), Kind::ClockSelector(access))
        }
        (0x0C, true) => some(id, vec![byte(d, 4)], Kind::ClockMultiplier),
        _ => None,
    }
}

/// Reads the device descriptor and the configuration numbered `active`, or the first one.
pub fn parse(raw: &[u8], active: Option<u8>) -> Descriptors {
    let mut found = Descriptors::default();
    let mut at = 0;
    if byte(raw, 1) == DEVICE {
        found.usb = number(raw, 2, 2) as u16;
        at = usize::from(byte(raw, 0)).max(2);
    }
    let mut configurations = Vec::new();
    while let Some(left) = raw.get(at..)
        && byte(left, 1) == CONFIGURATION
        && byte(left, 0) >= 9
    {
        let total = (number(left, 2, 2) as usize).clamp(9, left.len().max(9));
        let part = &left[..total.min(left.len())];
        configurations.push((byte(left, 5), part));
        at += total;
    }
    let chosen = (configurations.iter().find(|c| Some(c.0) == active)).or(configurations.first());
    if let Some((_, part)) = chosen {
        read(part, &mut found);
    }
    found
}

fn read(configuration: &[u8], found: &mut Descriptors) {
    let mut open: Option<Open> = None;
    // Inside a control interface, whose units are read.
    let mut control = false;
    let (mut controls, mut others) = (Vec::new(), Vec::new());
    for d in each(configuration) {
        match d[1] {
            INTERFACE => {
                found.alts.extend(open.take().and_then(Open::close));
                control = false;
                let (number, setting) = (byte(d, 2), byte(d, 3));
                let (class, part, protocol) = (byte(d, 5), byte(d, 6), byte(d, 7));
                if class != AUDIO {
                    continue;
                }
                let all = if part == CONTROL {
                    &mut controls
                } else {
                    &mut others
                };
                if !all.contains(&number) {
                    all.push(number);
                }
                // Class 3 is another language, and its DACs also speak one of these two.
                if part == CONTROL && setting == 0 {
                    control = protocol < 0x30;
                    found.functions.push(Function {
                        control: number,
                        second: protocol == 0x20,
                        units: Vec::new(),
                    });
                } else if part == STREAMING
                    && protocol < 0x30
                    && let Some(function) = found.functions.len().checked_sub(1)
                {
                    open = Some(Open {
                        function,
                        second: protocol == 0x20,
                        interface: number,
                        setting,
                        ..Open::default()
                    });
                }
            }
            CLASS_INTERFACE if control => {
                if let Some(function) = found.functions.last_mut()
                    && let Some(unit) = unit(d, function.second)
                    && function.unit(unit.id).is_none()
                {
                    function.units.push(unit);
                }
            }
            CLASS_INTERFACE => {
                if let Some(open) = &mut open {
                    match byte(d, 2) {
                        1 => open.general(d),
                        2 => open.format(d),
                        _ => {}
                    }
                }
            }
            ENDPOINT => {
                if let Some(open) = &mut open {
                    open.endpoint(d);
                }
            }
            COMPANION => {
                if let Some(last) = open.as_mut().and_then(|o| o.endpoints.last_mut()) {
                    last.0.burst = Some(number(d, 4, 2) as u16);
                }
            }
            CLASS_ENDPOINT => {
                if let Some(last) = open.as_mut().and_then(|o| o.endpoints.last_mut()) {
                    last.0.rate_control = byte(d, 2) == 1 && byte(d, 3) & 1 != 0;
                }
            }
            _ => {}
        }
    }
    found.alts.extend(open.take().and_then(Open::close));
    // A number both ways would be taken twice.
    others.retain(|n| !controls.contains(n));
    found.interfaces = controls;
    found.interfaces.append(&mut others);
}

/// The answer of a class 2 clock to GET RANGE: a count, then lowest, highest and step.
pub fn ranges(answer: &[u8]) -> Vec<Range> {
    let said = number(answer, 0, 2) as usize;
    let there = answer.len().saturating_sub(2) / 12;
    (0..said.min(there))
        .map(|i| Range {
            min: number(answer, 2 + 12 * i, 4),
            max: number(answer, 6 + 12 * i, 4),
            step: number(answer, 10 + 12 * i, 4),
        })
        .filter(|r| r.min > 0 && r.min <= r.max)
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Builds descriptors as the DACs send them.
    #[derive(Default)]
    pub struct Build(pub Vec<u8>);

    impl Build {
        pub fn add(mut self, body: &[u8]) -> Build {
            self.0.push(body.len() as u8 + 1);
            self.0.extend_from_slice(body);
            self
        }

        fn interface(self, number: u8, setting: u8, endpoints: u8, kind: [u8; 3]) -> Build {
            self.add(&[4, number, setting, endpoints, kind[0], kind[1], kind[2], 0])
        }

        /// With the device and the configuration before it.
        pub fn finish(self, usb: u16) -> Vec<u8> {
            let [low, high] = usb.to_le_bytes();
            let mut all = vec![18, 1, low, high, 0xEF, 2, 1, 64];
            all.extend([0xB1, 0x20, 0x86, 0x30, 0, 1, 1, 2, 0, 1]);
            let total = (self.0.len() + 9) as u16;
            let [low, high] = total.to_le_bytes();
            all.extend([9, 2, low, high, 2, 1, 0, 0x80, 50]);
            all.extend(self.0);
            all
        }
    }

    /// A stereo format of a class 2 DAC: the setting, the bytes and the bits of a sample.
    pub type Format = (u8, u8, u8);

    /// A class 2 DAC as the XMOS ones are: a clock, a feature unit, feedback and a HID button.
    pub fn second(formats: &[Format], size: u16, interval: u8) -> Vec<u8> {
        let [low, high] = size.to_le_bytes();
        let mut b = Build::default()
            .add(&[0x0B, 0, 2, 1, 0, 0x20, 0])
            .interface(0, 0, 0, [1, 1, 0x20])
            .add(&[0x24, 1, 0, 2, 0x0A, 0, 0, 0])
            // Clock 41, programmable and with a validity; selector 40 with one pin.
            .add(&[0x24, 0x0A, 41, 3, 7, 0, 0])
            .add(&[0x24, 0x0B, 40, 1, 41, 3, 0])
            .add(&[0x24, 2, 2, 1, 1, 0, 40, 2, 3, 0, 0, 0, 0, 0, 0, 0])
            .add(&[0x24, 6, 10, 2, 15, 0, 0, 0, 12, 0, 0, 0, 12, 0, 0, 0, 0])
            .add(&[0x24, 3, 20, 1, 3, 0, 10, 40, 0, 0, 0])
            .interface(1, 0, 0, [1, 2, 0x20]);
        for &(setting, bytes, bits) in formats {
            b = (b.interface(1, setting, 2, [1, 2, 0x20]))
                .add(&[0x24, 1, 2, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0])
                .add(&[0x24, 2, 1, bytes, bits])
                .add(&[5, 0x01, 0x05, low, high, interval])
                .add(&[0x25, 1, 0, 0, 0, 0, 0])
                .add(&[5, 0x81, 0x11, 4, 0, 4]);
        }
        // DSD, which is not PCM, then a button.
        b.interface(1, 9, 1, [1, 2, 0x20])
            .add(&[0x24, 1, 2, 0, 1, 0, 0, 0, 0x80, 2, 3, 0, 0, 0, 0])
            .add(&[0x24, 2, 1, 4, 32])
            .add(&[5, 0x01, 0x05, low, high, interval])
            .interface(3, 0, 1, [3, 0, 0])
            .add(&[5, 0x83, 3, 16, 0, 8])
            .finish(0x0200)
    }

    /// A class 1 headset adapter: a microphone, and an output with these rates. `sync` is the
    /// attributes of its endpoint.
    pub fn first(bytes: u8, bits: u8, size: u16, sync: u8, rates: &[u32]) -> Vec<u8> {
        let mut format = vec![0x24, 2, 1, 2, bytes, bits, rates.len() as u8];
        for rate in rates {
            format.extend(&rate.to_le_bytes()[..3]);
        }
        let [low, high] = size.to_le_bytes();
        let feedback = sync == 0x05;
        let mut b = Build::default()
            .interface(0, 0, 0, [1, 1, 0])
            .add(&[0x24, 1, 0, 1, 70, 0, 2, 1, 2])
            .add(&[0x24, 2, 1, 1, 1, 0, 2, 3, 0, 0, 0])
            .add(&[0x24, 6, 9, 1, 1, 1, 2, 2, 0])
            .add(&[0x24, 3, 3, 1, 3, 0, 9, 0])
            .add(&[0x24, 2, 4, 1, 2, 0, 1, 0, 0, 0, 0])
            .add(&[0x24, 6, 5, 4, 1, 3, 0, 0])
            .add(&[0x24, 3, 6, 1, 1, 0, 5, 0])
            .interface(1, 0, 0, [1, 2, 0])
            .interface(1, 1, 1 + u8::from(feedback), [1, 2, 0])
            .add(&[0x24, 1, 1, 1, 1, 0])
            .add(&format)
            .add(&[
                5,
                0x03,
                sync,
                low,
                high,
                1,
                0,
                if feedback { 0x84 } else { 0 },
            ])
            .add(&[0x25, 1, 1, 0, 0, 0]);
        if feedback {
            b = b.add(&[5, 0x84, 0x01, 3, 0, 1, 2, 0]);
        }
        b.interface(2, 0, 0, [1, 2, 0])
            .interface(2, 1, 1, [1, 2, 0])
            .add(&[0x24, 1, 6, 1, 1, 0])
            .add(&[0x24, 2, 1, 1, 2, 16, 1, 0x80, 0xBB, 0])
            .add(&[5, 0x82, 0x0D, 100, 0, 1, 0, 0])
            .add(&[0x25, 1, 1, 0, 0, 0])
            .interface(3, 0, 1, [3, 0, 0])
            .add(&[5, 0x87, 3, 4, 0, 10])
            .finish(0x0110)
    }

    #[test]
    fn a_class_2_dac_is_read_with_its_clock_volume_and_feedback() {
        let raw = second(&[(1, 2, 16), (2, 3, 24), (3, 4, 32)], 0x1400, 1);
        let d = parse(&raw, Some(1));
        assert_eq!(d.usb, 0x0200);
        assert_eq!(d.interfaces, [0, 1], "the button was taken");
        let formats: Vec<_> = d
            .alts
            .iter()
            .map(|a| (a.setting, a.store, a.bits))
            .collect();
        let pcm = [(1, 16, 16), (2, 24, 24), (3, 32, 32)];
        assert_eq!((&formats[..3], formats[3]), (&pcm[..], (9, 32, 32)));
        // The last one is for DSD.
        assert_eq!(d.alts.iter().position(|a| a.raw), Some(3));
        let alt = &d.alts[0];
        assert_eq!((alt.channels, alt.link, alt.interface), (2, 2, 1));
        assert_eq!(alt.data.sync, Sync::Async);
        assert_eq!(alt.data.address, 1);
        assert_eq!(alt.feedback.unwrap().address, 0x81);
        assert_eq!(alt.feedback.unwrap().shift(), 3);
        // Two extra transactions of 1024 bytes.
        assert_eq!(alt.data.capacity(Speed::High), 3 * 1024);

        let f = &d.functions[0];
        assert!(f.second);
        let clocks = f.clocks(2);
        assert_eq!(clocks.len(), 1);
        assert_eq!((clocks[0].id, clocks[0].rate), (41, Access::Write));
        assert!(clocks[0].valid);
        assert_eq!(clocks[0].picks, [(40, 1, true)]);
        let features = f.features(2);
        assert_eq!(features.len(), 1);
        assert_eq!(features[0].0, 10);
        let (mute, volume) = (Access::Write, Access::Write);
        assert_eq!(
            features[0].1,
            [
                (mute, volume),
                (Access::None, volume),
                (Access::None, volume)
            ]
        );
    }

    #[test]
    fn a_class_1_headset_is_read_without_its_microphone() {
        let raw = first(3, 24, 0x0126, 0x09, &[44_100, 48_000]);
        let d = parse(&raw, None);
        assert_eq!(d.interfaces, [0, 1, 2]);
        assert_eq!(d.alts.len(), 1, "the microphone is not a way to play");
        let alt = &d.alts[0];
        assert_eq!((alt.store, alt.bits, alt.channels), (24, 24, 2));
        assert!(alt.data.rate_control);
        assert_eq!(alt.data.sync, Sync::Adaptive);
        assert_eq!(alt.feedback, None);
        assert_eq!(alt.data.capacity(Speed::Full), 294);
        let has = |r| alt.rates.iter().any(|range| range.has(r));
        assert!(has(44_100) && has(48_000) && !has(96_000) && !has(46_000));
        // Only the feature unit of the headphones, not the one of the microphone.
        let features = d.functions[0].features(alt.link);
        assert_eq!(features.len(), 1);
        assert_eq!(features[0].0, 9);
        assert_eq!(features[0].1[1], (Access::None, Access::Write));
    }

    #[test]
    fn class_1_feedback_is_the_endpoint_the_output_names() {
        let d = parse(&first(3, 24, 600, 0x05, &[96_000]), None);
        let feedback = d.alts[0].feedback.unwrap();
        assert_eq!((feedback.address, feedback.shift()), (0x84, 0));
    }

    #[test]
    fn a_continuous_range_of_rates_takes_all_between() {
        let raw = Build::default()
            .interface(0, 0, 0, [1, 1, 0])
            .interface(1, 1, 1, [1, 2, 0])
            .add(&[0x24, 1, 1, 1, 1, 0])
            .add(&[0x24, 2, 1, 2, 2, 16, 0, 0x40, 0x1F, 0, 0x00, 0x77, 1])
            .add(&[5, 1, 9, 200, 1, 1, 0, 0])
            .finish(0x0110);
        let d = parse(&raw, None);
        let range = &d.alts[0].rates[0];
        assert!(range.has(44_100) && range.has(8_000) && range.has(96_000));
        assert!(!range.has(192_000));
    }

    #[test]
    fn the_rates_of_a_clock_are_read_and_a_broken_answer_is_not_trusted() {
        let mut answer = vec![2, 0];
        for n in [44_100u32, 48_000, 3_900, 88_200, 192_000, 0] {
            answer.extend(n.to_le_bytes());
        }
        let all = ranges(&answer);
        assert!(all[0].has(44_100) && all[0].has(48_000) && !all[0].has(46_000));
        // Without a step only the two ends count.
        assert!(all[1].has(192_000) && !all[1].has(96_000));
        answer[0] = 200;
        assert_eq!(ranges(&answer).len(), 2);
        assert_eq!(ranges(&answer[..20]).len(), 1);
        assert!(ranges(&[]).is_empty() && ranges(&[9]).is_empty());
    }

    #[test]
    fn super_speed_says_how_much_fits() {
        let raw = Build::default()
            .interface(0, 0, 0, [1, 1, 0x20])
            .interface(1, 1, 1, [1, 2, 0x20])
            .add(&[0x24, 1, 2, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0])
            .add(&[0x24, 2, 1, 4, 32])
            .add(&[5, 1, 5, 0, 4, 1])
            .add(&[0x30, 1, 0, 0, 8])
            .finish(0x0300);
        let d = parse(&raw, None);
        assert_eq!(d.alts[0].data.capacity(Speed::Super), 2048);
        assert_eq!(d.alts[0].data.capacity(Speed::High), 1024);
    }

    #[test]
    fn clocks_that_point_at_each_other_do_not_hang() {
        let raw = Build::default()
            .interface(0, 0, 0, [1, 1, 0x20])
            .add(&[0x24, 2, 2, 1, 1, 0, 40, 2, 3, 0, 0, 0, 0, 0, 0, 0])
            .add(&[0x24, 0x0B, 40, 3, 40, 42, 41, 3, 0])
            .add(&[0x24, 0x0C, 42, 40, 0, 0])
            .add(&[0x24, 0x0A, 41, 1, 1, 0, 0])
            .add(&[0x24, 6, 10, 10, 15, 0, 0, 0, 0])
            .finish(0x0200);
        let d = parse(&raw, None);
        let clocks = d.functions[0].clocks(2);
        assert_eq!(clocks.len(), 1);
        assert_eq!(clocks[0].picks, [(40, 3, true)]);
        assert_eq!(clocks[0].rate, Access::Read);
        assert!(d.functions[0].features(2).is_empty());
    }

    /// Everything the rest of the driver asks of descriptors.
    fn ask(raw: &[u8]) {
        for active in [None, Some(1), Some(7)] {
            let d = parse(raw, active);
            for alt in &d.alts {
                assert!(matches!(alt.store, 16 | 24 | 32) && alt.bits <= alt.store);
                assert!(alt.data.capacity(Speed::Full) > 0);
                for speed in [Speed::High, Speed::Super] {
                    alt.data.capacity(speed);
                }
                alt.data.shift();
                let function = &d.functions[alt.function];
                function.clocks(alt.link);
                function.features(alt.link);
                let _ = alt.rates.iter().any(|r| r.has(44_100));
            }
        }
        ranges(raw);
    }

    #[test]
    fn broken_descriptors_never_panic_or_hang() {
        let samples = [
            second(&[(1, 2, 16), (2, 3, 24), (3, 4, 32)], 0x1400, 1),
            first(3, 24, 0x0126, 0x05, &[44_100, 48_000, 96_000]),
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for sample in &samples {
            for end in 0..=sample.len() {
                ask(&sample[..end]);
                ask(&sample[end..]);
            }
            // Each length, broken in the ways that matter most.
            for at in 0..sample.len() {
                for value in [0, 1, 2, 3, 127, 255] {
                    let mut raw = sample.clone();
                    raw[at] = value;
                    ask(&raw);
                }
            }
            for _ in 0..20_000 {
                let mut raw = sample.clone();
                for _ in 0..1 + random() % 8 {
                    let at = random() % raw.len();
                    raw[at] = random() as u8;
                }
                if random().is_multiple_of(4) {
                    raw.truncate(random() % raw.len());
                }
                ask(&raw);
            }
        }
    }
}
