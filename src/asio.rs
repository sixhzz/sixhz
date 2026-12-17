//! Plays through the ASIO driver of a DAC, which Windows has no part in: neither its mixer nor
//! its volume. The volume here is therefore one of its own, which begins low; see
//! [`super::is_direct`].
//!
//! An ASIO driver is a COM object that has to live on the thread that made it, with a message
//! loop. It asks for sound from a thread of its own, and passes nothing to say who it asks: that
//! is why only one driver is loaded at a time, and why the sound it gets is in a static.
//!
//! A driver is code of its maker that runs inside the app. It is loaded only when the listener
//! chose it and something plays; the list comes from the registry alone.
//!
//! ASIO is a trademark and software of Steinberg Media Technologies GmbH. This file was written
//! from the published interface, without code of its SDK.

use super::{ASIO, Converter, DeviceInfo, Layout, Port, SignalPath, Stream};
use crate::decode::PcmFormat;
use crate::dsd::Way;
use anyhow::{Result, anyhow};
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetDesktopWindow, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
};
use windows_sys::core::GUID;

/// Begins the name of each of these outputs, in the list and in the signal path.
pub const NAMED: &str = "ASIO: ";

/// Why a driver did not play, in words for the listener.
#[derive(Debug, Clone, PartialEq)]
pub struct Trouble(String);

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Trouble {}

fn trouble<T>(text: impl Into<String>) -> Result<T, Trouble> {
    Err(Trouble(text.into()))
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A text in the registry.
fn text_at(root: HKEY, path: &str, name: &str) -> Option<String> {
    let (path, name) = (wide(path), wide(name));
    let mut text = [0u16; 260];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: both names end in zero, and `bytes` is the size of `text`.
    let failed = unsafe {
        RegGetValueW(
            root,
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let text = &text[..(bytes as usize / 2).min(text.len())];
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    (failed == 0).then(|| String::from_utf16_lossy(&text[..end]))
}

/// The ASIO drivers installed, by name. Nothing of them is loaded.
pub fn drivers() -> Vec<DeviceInfo> {
    const ALL: &str = "SOFTWARE\\ASIO";
    let mut key: HKEY = null_mut();
    // SAFETY: the name ends in zero, and `key` is closed below.
    let failed = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(ALL).as_ptr(),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if failed != 0 {
        return Vec::new();
    }
    let mut found: Vec<DeviceInfo> = Vec::new();
    for at in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: `length` is the size of `name`, and the rest is not asked for.
        let failed = unsafe {
            RegEnumKeyExW(
                key,
                at,
                name.as_mut_ptr(),
                &mut length,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if failed != 0 {
            break;
        }
        let name = String::from_utf16_lossy(&name[..length as usize]);
        let path = format!("{ALL}\\{name}");
        let Some(class) = text_at(HKEY_LOCAL_MACHINE, &path, "CLSID") else {
            continue;
        };
        // One that was taken off the PC often leaves its name behind.
        let file = format!("CLSID\\{class}\\InprocServer32");
        if class_of(&class).is_none() || text_at(HKEY_CLASSES_ROOT, &file, "").is_none() {
            continue;
        }
        let shown = text_at(HKEY_LOCAL_MACHINE, &path, "Description")
            .filter(|d| !d.trim().is_empty())
            .unwrap_or(name);
        let id = format!("{ASIO}{}", class.to_lowercase());
        if !found.iter().any(|d| d.id == id) {
            let name = format!("{NAMED}{}", shown.trim());
            found.push(DeviceInfo { id, name });
        }
    }
    // SAFETY: opened above.
    unsafe { RegCloseKey(key) };
    found.sort_by_key(|d| d.name.to_lowercase());
    found
}

/// True while the driver with this id is installed. Whether its DAC is there, only it knows.
pub fn installed(id: &str) -> bool {
    drivers().iter().any(|d| d.id == id)
}

fn class_of(text: &str) -> Option<GUID> {
    let text = wide(text);
    let mut class = GUID::from_u128(0);
    // SAFETY: the text ends in zero.
    (unsafe { CLSIDFromString(text.as_ptr(), &mut class) } == 0).then_some(class)
}

/// The interface of every ASIO driver. On 64-bit Windows its methods are called like any other
/// function, with the object first.
#[repr(C)]
struct Asio {
    table: *const Table,
}

type This = *mut Asio;

#[repr(C)]
struct Table {
    query: unsafe extern "system" fn(This, *const GUID, *mut *mut c_void) -> i32,
    add: unsafe extern "system" fn(This) -> u32,
    release: unsafe extern "system" fn(This) -> u32,
    init: unsafe extern "system" fn(This, HWND) -> i32,
    name: unsafe extern "system" fn(This, *mut c_char),
    version: unsafe extern "system" fn(This) -> i32,
    error: unsafe extern "system" fn(This, *mut c_char),
    start: unsafe extern "system" fn(This) -> i32,
    stop: unsafe extern "system" fn(This) -> i32,
    channels: unsafe extern "system" fn(This, *mut i32, *mut i32) -> i32,
    latencies: unsafe extern "system" fn(This, *mut i32, *mut i32) -> i32,
    sizes: unsafe extern "system" fn(This, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    can_rate: unsafe extern "system" fn(This, f64) -> i32,
    rate: unsafe extern "system" fn(This, *mut f64) -> i32,
    set_rate: unsafe extern "system" fn(This, f64) -> i32,
    clocks: unsafe extern "system" fn(This, *mut c_void, *mut i32) -> i32,
    set_clock: unsafe extern "system" fn(This, i32) -> i32,
    position: unsafe extern "system" fn(This, *mut c_void, *mut c_void) -> i32,
    channel: unsafe extern "system" fn(This, *mut Channel) -> i32,
    create: unsafe extern "system" fn(This, *mut Buffer, i32, i32, *const Callbacks) -> i32,
    dispose: unsafe extern "system" fn(This) -> i32,
    panel: unsafe extern "system" fn(This) -> i32,
    future: unsafe extern "system" fn(This, i32, *mut c_void) -> i32,
    ready: unsafe extern "system" fn(This) -> i32,
}

#[repr(C)]
struct Channel {
    number: i32,
    input: i32,
    active: i32,
    group: i32,
    kind: i32,
    name: [c_char; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    input: i32,
    channel: i32,
    halves: [*mut u8; 2],
}

#[repr(C)]
struct Callbacks {
    switch: extern "system" fn(i32, i32),
    rate: extern "system" fn(f64),
    message: extern "system" fn(i32, i32, *mut c_void, *mut f64) -> i32,
    switch_at: extern "system" fn(*mut c_void, i32, i32) -> *mut c_void,
}

/// Drivers keep the address, so this is there for good.
static CALLBACKS: Callbacks = Callbacks {
    switch: on_switch,
    rate: on_rate,
    message: on_message,
    switch_at: on_switch_at,
};

/// What `future` is asked, and what it says when it did that.
const SET_FORMAT: i32 = 0x2311_1961;
const DONE: i32 = 0x3F48_47A0;

/// PCM is 0 and DSD is 1.
#[repr(C)]
struct IoFormat {
    kind: i32,
    rest: [u8; 508],
}

/// How the bytes of the converter become samples of the driver.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Same,
    /// The bits are at the low end of 32.
    Low(u32),
    Float,
    Double,
    /// One bit for each sample, the first in time at the top, or at the bottom.
    Dsd {
        reversed: bool,
    },
}

/// A sample type of ASIO: what the converter makes for it, how that is turned into it, and its
/// bytes. `None` for the ones of computers of another kind.
fn sample(kind: i32) -> Option<(Layout, Kind, usize)> {
    let int = |store, valid| Layout::Int { store, valid };
    Some(match kind {
        16 => (int(16, 16), Kind::Same, 2),
        17 => (int(24, 24), Kind::Same, 3),
        18 => (int(32, 32), Kind::Same, 4),
        // 24 bits are all that one of these keeps. Rounding to them before gives the dither.
        19 => (int(32, 24), Kind::Float, 4),
        20 => (int(32, 32), Kind::Double, 8),
        24 => (int(32, 16), Kind::Low(16), 4),
        25 => (int(32, 18), Kind::Low(14), 4),
        26 => (int(32, 20), Kind::Low(12), 4),
        27 => (int(32, 24), Kind::Low(8), 4),
        32 => (int(32, 32), Kind::Dsd { reversed: true }, 4),
        33 => (int(32, 32), Kind::Dsd { reversed: false }, 4),
        _ => return None,
    })
}

/// Frames of one channel, out of `from`, where `channels` of them take turns.
fn place(kind: Kind, bytes: usize, from: &[u8], channels: usize, c: usize, out: &mut [u8]) {
    let frames = from.chunks_exact(bytes * channels);
    let each = frames.map(|f| &f[c * bytes..][..bytes]);
    let four = |s: &[u8]| i32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    match kind {
        Kind::Same => (out.chunks_exact_mut(bytes).zip(each)).for_each(|(o, s)| {
            o.copy_from_slice(s);
        }),
        Kind::Low(by) => (out.as_chunks_mut::<4>().0.iter_mut().zip(each)).for_each(|(o, s)| {
            o.copy_from_slice(&(four(s) >> by).to_le_bytes());
        }),
        Kind::Float => (out.as_chunks_mut::<4>().0.iter_mut().zip(each)).for_each(|(o, s)| {
            let v = (f64::from(four(s)) / 2_147_483_648.0) as f32;
            o.copy_from_slice(&v.to_le_bytes());
        }),
        Kind::Double => (out.as_chunks_mut::<8>().0.iter_mut().zip(each)).for_each(|(o, s)| {
            let v = f64::from(four(s)) / 2_147_483_648.0;
            o.copy_from_slice(&v.to_le_bytes());
        }),
        Kind::Dsd { reversed } => {
            (out.as_chunks_mut::<4>().0.iter_mut().zip(each)).for_each(|(o, s)| {
                for (o, &s) in o.iter_mut().zip(s) {
                    *o = if reversed { s.reverse_bits() } else { s };
                }
            })
        }
    }
}

/// The half of the buffer the driver wants filled, for each channel.
struct Halves(Vec<[*mut u8; 2]>);

// SAFETY: the addresses are used only by `Ring::fill`, while the driver that owns them is there.
unsafe impl Send for Halves {}
unsafe impl Sync for Halves {}

#[derive(Default)]
struct Held {
    bytes: VecDeque<u8>,
    /// What goes out now, in one piece.
    part: Vec<u8>,
}

/// The sound between the output thread and the driver.
struct Ring {
    held: Mutex<Held>,
    moved: Condvar,
    halves: Halves,
    kind: Kind,
    /// Bytes of a sample in here and for the driver, and frames of a half.
    from: usize,
    to: usize,
    size: usize,
    /// The frames that fit.
    room: usize,
}

impl Ring {
    fn channels(&self) -> usize {
        self.halves.0.len()
    }

    fn frame(&self) -> usize {
        self.from * self.channels()
    }

    fn frames(&self) -> usize {
        lock(&self.held).bytes.len() / self.frame()
    }

    /// The driver plays the other half now, and `half` is filled. Without sound it gets silence.
    fn fill(&self, half: usize) {
        let mut held = lock(&self.held);
        let held = &mut *held;
        let bytes = (self.size * self.frame()).min(held.bytes.len());
        held.part.clear();
        held.part.extend(held.bytes.drain(..bytes));
        self.hand_out(half, &held.part);
        self.moved.notify_all();
    }

    fn hand_out(&self, half: usize, part: &[u8]) {
        let quiet = match self.kind {
            Kind::Dsd { reversed } if reversed => crate::dsd::SILENCE.reverse_bits(),
            Kind::Dsd { .. } => crate::dsd::SILENCE,
            _ => 0,
        };
        for (c, halves) in self.halves.0.iter().enumerate() {
            if halves[half].is_null() {
                continue;
            }
            // SAFETY: the driver made each half for `size` samples of `to` bytes, and takes them
            // back only after `NOW` let go of this.
            let out = unsafe { std::slice::from_raw_parts_mut(halves[half], self.size * self.to) };
            let sound = part.len() / self.frame() * self.to;
            out[sound..].fill(quiet);
            place(self.kind, self.from, part, self.channels(), c, out);
        }
    }
}

/// The sound the loaded driver asks for.
static NOW: Mutex<Option<Arc<Ring>>> = Mutex::new(None);
/// The driver wants to be opened anew: its panel was used, or the DAC changed.
static AGAIN: AtomicBool = AtomicBool::new(false);
/// The rate the driver was set to.
static RATE: AtomicU32 = AtomicU32::new(0);
/// Told after each half, when the driver wants to know that it is ready.
static TELL: Mutex<Option<Told>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Told(This);

// SAFETY: `ready` is the one method meant to be called from the thread of the driver, and it is
// called only until `TELL` is emptied, which is before the driver goes.
unsafe impl Send for Told {}

extern "system" fn on_switch(half: i32, _: i32) {
    let _ = catch_unwind(|| {
        if let Some(ring) = &*lock(&NOW) {
            ring.fill((half & 1) as usize);
        }
        // Some drivers answer this with another call, so `NOW` is free again.
        let told = *lock(&TELL);
        if let Some(Told(this)) = told {
            // SAFETY: see `Told`.
            unsafe { ((*(*this).table).ready)(this) };
        }
    });
}

extern "system" fn on_switch_at(_: *mut c_void, half: i32, direct: i32) -> *mut c_void {
    on_switch(half, direct);
    null_mut()
}

extern "system" fn on_rate(rate: f64) {
    if rate > 0.0 && rate as u32 != RATE.load(SeqCst) {
        AGAIN.store(true, SeqCst);
    }
}

extern "system" fn on_message(what: i32, value: i32, _: *mut c_void, _: *mut f64) -> i32 {
    const KNOWS: i32 = 1;
    const VERSION: i32 = 2;
    const RESET: i32 = 3;
    const SIZE: i32 = 4;
    const RESYNC: i32 = 5;
    const LATENCIES: i32 = 6;
    match what {
        KNOWS => i32::from(matches!(value, VERSION | RESET | SIZE | RESYNC | LATENCIES)),
        VERSION => 2,
        RESET | SIZE => {
            AGAIN.store(true, SeqCst);
            1
        }
        RESYNC | LATENCIES => 1,
        _ => 0,
    }
}

/// A loaded driver, on the thread that made it.
struct Driver {
    this: This,
    buffers: bool,
    going: Cell<bool>,
    dsd: bool,
}

/// Makes the object of a driver, on the thread where it will live.
type Maker = Box<dyn FnOnce() -> Result<This, Trouble> + Send>;

/// Calls a method of the driver.
macro_rules! ask {
    ($driver:expr, $method:ident $(, $arg:expr)*) => {{
        let this = $driver.this;
        // SAFETY: the object is alive until `Driver` is dropped, and the arguments outlive the
        // call, which is on the thread that made the object.
        unsafe { ((*(*this).table).$method)(this $(, $arg)*) }
    }};
}

impl Driver {
    fn new(make: Maker) -> Result<Driver, Trouble> {
        let driver = Driver {
            this: make()?,
            buffers: false,
            going: Cell::new(false),
            dsd: false,
        };
        if ask!(driver, init, GetDesktopWindow()) == 0 {
            return trouble(match driver.said() {
                Some(text) => format!("ele não abriu ({text})"),
                None => "ele não abriu. Veja se o DAC está ligado".into(),
            });
        }
        Ok(driver)
    }

    fn start(&self) -> Result<(), Trouble> {
        self.going.set(true);
        self.check(ask!(self, start), "ele não começou a tocar")
    }

    fn stop(&self) {
        if self.going.replace(false) {
            ask!(self, stop);
        }
    }

    /// What the driver says about its last error.
    fn said(&self) -> Option<String> {
        // Drivers may write 124 letters here. Some write more.
        let mut text = [0u8; 512];
        ask!(self, error, text.as_mut_ptr().cast());
        let end = text.iter().position(|&b| b == 0)?;
        let text = String::from_utf8_lossy(&text[..end]).trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    fn check(&self, code: i32, what: &str) -> Result<(), Trouble> {
        if code == 0 || code == DONE {
            return Ok(());
        }
        let text = self.said().map(|t| format!(", {t}")).unwrap_or_default();
        trouble(format!("{what} (erro {code}{text})"))
    }

    /// Switches between PCM and DSD.
    fn take_dsd(&mut self, dsd: bool) -> bool {
        let mut format = IoFormat {
            kind: dsd.into(),
            rest: [0; 508],
        };
        let done = ask!(self, future, SET_FORMAT, (&raw mut format).cast());
        let done = done == DONE || done == 0;
        if done {
            self.dsd = dsd;
        }
        done
    }

    /// Sets the first of `rates` that the driver takes.
    fn tune(&self, rates: &[u32]) -> Result<u32, Trouble> {
        for &rate in rates {
            let wanted = f64::from(rate);
            if ask!(self, can_rate, wanted) != 0 {
                continue;
            }
            let mut now = 0.0;
            let known = ask!(self, rate, &mut now) == 0;
            if (known && now == wanted) || ask!(self, set_rate, wanted) == 0 {
                return Ok(rate);
            }
        }
        let rate = rates.first().copied().unwrap_or(0);
        trouble(format!("ele não aceita {} kHz", super::khz(rate)))
    }

    /// Gets ready to play, up to the start.
    fn set_up(&mut self, want: &Wanted) -> Result<Opened, Trouble> {
        let format = want.format;
        let native = format.dsd == Some(Way::Native);
        // A frame of plain DSD here is 32 of its samples.
        let each = if native { 32 } else { 1 };
        if native && !self.take_dsd(true) {
            return trouble("ele não leva DSD nativo");
        }
        let rates: Vec<u32> = want.rates.iter().map(|r| r * each).collect();
        let rate = self.tune(&rates)?;
        RATE.store(rate, SeqCst);

        let (mut ins, mut outs) = (0, 0);
        self.check(ask!(self, channels, &mut ins, &mut outs), "sem saídas")?;
        let channels = match i32::from(format.channels) {
            n if format.is_raw() && (n < 2 || n > outs) => return trouble("faltam saídas"),
            n if n > 2 && n <= outs => n,
            _ if outs >= 2 => 2,
            1 if outs == 1 => 1,
            _ => return trouble("ele não tem saída estéreo"),
        };
        let mut found = None;
        for number in 0..channels {
            let mut about = Channel {
                number,
                input: 0,
                active: 0,
                group: 0,
                kind: -1,
                name: [0; 32],
            };
            self.check(ask!(self, channel, &mut about), "a saída não respondeu")?;
            if found.is_some_and(|kind| kind != about.kind) {
                return trouble("as saídas dele são diferentes entre si");
            }
            found = Some(about.kind);
        }
        let code = found.unwrap_or(-1);
        let Some((layout, kind, to)) = sample(code) else {
            return trouble(format!("ele usa um formato desconhecido ({code})"));
        };
        let fits = match format.dsd {
            Some(Way::Native) => matches!(kind, Kind::Dsd { .. }),
            // The marks of DoP have to come out where they went in.
            Some(Way::Dop) => {
                matches!(kind, Kind::Same | Kind::Low(8)) && !matches!(code, 16 | 24..=26)
            }
            _ => !matches!(kind, Kind::Dsd { .. }),
        };
        if !fits {
            return trouble("ele não leva DSD assim");
        }

        let (mut least, mut most, mut size, mut step) = (0, 0, 0, 0);
        let asked = ask!(self, sizes, &mut least, &mut most, &mut size, &mut step);
        self.check(asked, "sem tamanho de buffer")?;
        if size <= 0 || size > 1 << 22 || size % each as i32 != 0 {
            return trouble(format!("o buffer dele não serve ({size})"));
        }
        let mut buffers: Vec<Buffer> = (0..channels)
            .map(|channel| Buffer {
                input: 0,
                channel,
                halves: [null_mut(); 2],
            })
            .collect();
        AGAIN.store(false, SeqCst);
        let made = ask!(
            self,
            create,
            buffers.as_mut_ptr(),
            channels,
            size,
            &raw const CALLBACKS
        );
        self.check(made, "ele não abriu os buffers")?;
        self.buffers = true;

        let size = size as usize / each as usize;
        let rate = rate / each;
        let ring = Arc::new(Ring {
            held: Mutex::default(),
            moved: Condvar::new(),
            halves: Halves(buffers.iter().map(|b| b.halves).collect()),
            kind,
            from: layout.bytes(),
            to,
            size,
            // 30 ms leaves room for a busy PC, and is still quick to react.
            room: (3 * size)
                .max(rate as usize * 3 / 100)
                .next_multiple_of(size),
        });
        {
            let mut held = lock(&ring.held);
            held.bytes.reserve(ring.room * ring.frame());
            held.part.reserve(size * ring.frame());
        }
        // Until the first call, what is there would be heard.
        ring.hand_out(0, &[]);
        ring.hand_out(1, &[]);
        let (mut slow_in, mut slow_out) = (0, 0);
        let told = ask!(self, latencies, &mut slow_in, &mut slow_out) == 0;
        let latency = if told { slow_out.max(0) as usize } else { 0 };
        *lock(&NOW) = Some(ring.clone());
        if ask!(self, ready) == 0 {
            *lock(&TELL) = Some(Told(self.this));
        }
        Ok(Opened {
            ring,
            layout,
            rate,
            channels: channels as u16,
            latency: latency / each as usize,
        })
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stop();
        // Waits for a call that is being answered. After this, others find nothing.
        *lock(&TELL) = None;
        *lock(&NOW) = None;
        if self.buffers {
            ask!(self, dispose);
        }
        if self.dsd {
            self.take_dsd(false);
        }
        ask!(self, release);
    }
}

struct Wanted {
    format: PcmFormat,
    rates: Vec<u32>,
}

struct Opened {
    ring: Arc<Ring>,
    layout: Layout,
    /// Frames a second, as the engine counts them.
    rate: u32,
    channels: u16,
    latency: usize,
}

enum Order {
    Start(SyncSender<Result<(), Trouble>>),
    Stop(SyncSender<()>),
    Panel,
}

/// Wakes the thread of the driver.
struct Bell(HANDLE);

// SAFETY: an event of Windows may be used from any thread.
unsafe impl Send for Bell {}
unsafe impl Sync for Bell {}

impl Bell {
    fn new() -> Bell {
        // SAFETY: an event without a name, that goes off by itself.
        Bell(unsafe { CreateEventW(null(), 0, 0, null()) })
    }

    fn ring(&self) {
        // SAFETY: the handle is open until this is dropped.
        unsafe { SetEvent(self.0) };
    }

    /// Waits for the bell or a message of a window of the driver, and deals with the messages.
    fn wait(&self) {
        // SAFETY: the handle is open until this is dropped, and `message` is filled before use.
        unsafe {
            MsgWaitForMultipleObjectsEx(1, &self.0, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for Bell {
    fn drop(&mut self) {
        // SAFETY: opened in `new`, and nobody has it any more.
        unsafe { CloseHandle(self.0) };
    }
}

/// True while a driver is loaded.
static LOADED: Mutex<bool> = Mutex::new(false);
static UNLOADED: Condvar = Condvar::new();

/// The right to have a driver loaded.
struct Turn;

impl Turn {
    /// The last driver may still be going.
    fn take() -> Result<Turn, Trouble> {
        let wait = Duration::from_secs(3);
        let loaded = UNLOADED.wait_timeout_while(lock(&LOADED), wait, |loaded| *loaded);
        let (mut loaded, _) = loaded.unwrap_or_else(|e| e.into_inner());
        if *loaded {
            return trouble("o painel dele está aberto, ou ele parou de responder");
        }
        *loaded = true;
        Ok(Turn)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *lock(&LOADED) = false;
        UNLOADED.notify_all();
    }
}

/// The driver that plays, to show its panel.
static PLAYS: Mutex<Option<(Sender<Order>, Arc<Bell>)>> = Mutex::new(None);

/// Shows the panel of the driver that plays. False when none does.
pub fn panel() -> bool {
    let plays = lock(&PLAYS);
    plays.as_ref().is_some_and(|(orders, bell)| {
        let sent = orders.send(Order::Panel).is_ok();
        bell.ring();
        sent
    })
}

pub fn plays() -> bool {
    lock(&PLAYS).is_some()
}

/// The life of a driver, on a thread of its own.
fn live(
    make: Maker,
    want: &Wanted,
    tell: &SyncSender<Result<Opened, Trouble>>,
    orders: &Receiver<Order>,
    bell: &Bell,
) {
    let opened = Driver::new(make).and_then(|mut d| d.set_up(want).map(|o| (d, o)));
    let driver = match opened {
        Ok((driver, opened)) => {
            if tell.send(Ok(opened)).is_err() {
                return;
            }
            driver
        }
        Err(e) => {
            let _ = tell.send(Err(e));
            return;
        }
    };
    loop {
        match orders.try_recv() {
            Ok(Order::Start(done)) => {
                let _ = done.send(driver.start());
            }
            Ok(Order::Stop(done)) => {
                driver.stop();
                let _ = done.send(());
            }
            Ok(Order::Panel) => {
                ask!(driver, panel);
            }
            Err(TryRecvError::Empty) => bell.wait(),
            Err(TryRecvError::Disconnected) => break,
        }
    }
}

/// The driver as the engine sees it.
struct Playing {
    ring: Arc<Ring>,
    latency: usize,
    rate: u32,
    /// `None` once the thread was told to end.
    orders: Option<Sender<Order>>,
    bell: Arc<Bell>,
    ended: Receiver<()>,
}

impl Playing {
    fn order<T>(&self, order: impl FnOnce(SyncSender<T>) -> Order) -> Option<T> {
        let (done, answer) = mpsc::sync_channel(1);
        self.orders.as_ref()?.send(order(done)).ok()?;
        self.bell.ring();
        answer.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// How long it takes until everything here was heard.
    fn left(&self) -> Duration {
        let frames = self.ring.frames() + self.latency;
        Duration::from_secs_f64(frames as f64 / f64::from(self.rate.max(1)))
    }
}

impl Port for Playing {
    fn wait(&self, ms: u32) -> bool {
        let ring = &self.ring;
        let enough = (ring.room - ring.size) * ring.frame();
        let wait = Duration::from_millis(ms.into());
        let full = |held: &mut Held| held.bytes.len() > enough && !AGAIN.load(SeqCst);
        let held = (ring.moved).wait_timeout_while(lock(&ring.held), wait, full);
        let (held, _) = held.unwrap_or_else(|e| e.into_inner());
        held.bytes.len() <= enough || AGAIN.load(SeqCst)
    }

    fn space(&self) -> Result<usize> {
        if AGAIN.load(SeqCst) {
            return Err(anyhow!("the ASIO driver asked to be opened again"));
        }
        Ok(self.ring.room.saturating_sub(self.ring.frames()))
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        lock(&self.ring.held).bytes.extend(bytes);
        Ok(())
    }

    /// What is missing becomes silence in [`Ring::fill`].
    fn patient(&self) -> bool {
        true
    }

    fn pending(&self) -> u64 {
        (self.ring.frames() + self.latency) as u64
    }

    fn start(&self) -> Result<()> {
        match self.order(Order::Start) {
            Some(started) => Ok(started?),
            None => Err(Trouble("ele parou de responder".into()).into()),
        }
    }

    fn drain(&self) {
        let until = Instant::now() + self.left() + Duration::from_millis(50);
        while self.ring.frames() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        // What the driver has by now is on its way out.
        std::thread::sleep(self.left().min(Duration::from_millis(500)));
    }

    fn stop(&self) {
        self.order(Order::Stop);
        lock(&self.ring.held).bytes.clear();
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        *lock(&PLAYS) = None;
        self.orders = None;
        self.bell.ring();
        // A driver that hangs, or with its panel open, must not hold the app.
        let _ = self.ended.recv_timeout(Duration::from_secs(3));
    }
}

fn open_with(
    name: &str,
    format: PcmFormat,
    rates: &[u32],
    make: Maker,
) -> Result<(Stream, SignalPath)> {
    let turn = Turn::take()?;
    let (tell, told) = mpsc::sync_channel(1);
    let (orders, taken) = mpsc::channel();
    let (end, ended) = mpsc::sync_channel::<()>(0);
    let bell = Arc::new(Bell::new());
    let want = Wanted {
        format,
        rates: rates.to_vec(),
    };
    let rung = bell.clone();
    std::thread::Builder::new()
        .name("asio".into())
        .spawn(move || {
            // Dropped last, so that the next driver comes after the end of this one.
            let _ends = (end, turn);
            // SAFETY: ended below, on this same thread, after the driver is gone.
            let joined = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) } >= 0;
            let life = AssertUnwindSafe(|| live(make, &want, &tell, &taken, &rung));
            if catch_unwind(life).is_err() {
                crate::log::write("the thread of the ASIO driver failed");
            }
            if joined {
                // SAFETY: see above.
                unsafe { CoUninitialize() };
            }
        })?;
    let opened = match told.recv_timeout(Duration::from_secs(10)) {
        Ok(opened) => opened?,
        Err(_) => return Err(Trouble("ele parou de responder".into()).into()),
    };
    *lock(&PLAYS) = Some((orders.clone(), bell.clone()));
    let Opened {
        ring,
        layout,
        rate,
        channels,
        latency,
    } = opened;
    let port = Playing {
        ring,
        latency,
        rate,
        orders: Some(orders),
        bell,
        ended,
    };
    let Layout::Int { valid: bits, .. } = layout else {
        return Err(anyhow!("no such layout"));
    };
    let stream = Stream {
        port: Box::new(port),
        format,
        rate,
        resampler: None,
        converter: Converter::new(layout, format, rate, channels),
        exclusive: true,
        fallback: false,
        wide: false,
        started: false,
    };
    let path = SignalPath {
        device: name.into(),
        source: format,
        exclusive: true,
        out_bits: bits,
        out_rate: rate,
        out_channels: channels,
        fallback: None,
    };
    Ok((stream, path))
}

/// Opens the driver with this id at the first of `rates` it takes.
pub(super) fn open(id: &str, format: PcmFormat, rates: &[u32]) -> Result<(Stream, SignalPath)> {
    let Some(driver) = drivers().into_iter().find(|d| d.id == id) else {
        return Err(Trouble("ele não está mais instalado".into()).into());
    };
    let class = id.strip_prefix(ASIO).and_then(class_of);
    let class = class.ok_or_else(|| Trouble("ele está mal instalado".into()))?;
    let make = move || {
        let mut this: *mut c_void = null_mut();
        // SAFETY: the class outlives the call. A driver answers to its class as its interface.
        let failed = unsafe {
            CoCreateInstance(&class, null_mut(), CLSCTX_INPROC_SERVER, &class, &mut this)
        };
        if failed < 0 || this.is_null() {
            return trouble(format!("o Windows não o carregou (erro {failed:#010x})"));
        }
        Ok(this.cast())
    };
    open_with(&driver.name, format, rates, Box::new(make))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::{Level, rates};
    use std::thread::JoinHandle;

    /// Only one driver at a time, also in the tests.
    static ONE: Mutex<()> = Mutex::new(());

    /// A driver as a DAC brings it, with a thread that asks for sound.
    #[repr(C)]
    struct Fake {
        table: *const Table,
        set: Arc<Set>,
        beat: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
        memory: Vec<[Vec<u8>; 2]>,
    }

    struct Set {
        kind: i32,
        takes: Vec<u32>,
        outs: i32,
        fails: bool,
        rate: AtomicU32,
        dsd: AtomicBool,
        /// What went out on each channel.
        heard: Mutex<Vec<Vec<u8>>>,
        life: Mutex<Vec<&'static str>>,
    }

    const SIZE: i32 = 256;

    fn fake(this: This) -> &'static mut Fake {
        // SAFETY: `this` was made from a `Fake` below, and each test has its own.
        unsafe { &mut *this.cast::<Fake>() }
    }

    fn note(this: This, what: &'static str) {
        fake(this).set.life.lock().unwrap().push(what);
    }

    unsafe extern "system" fn query(_: This, _: *const GUID, _: *mut *mut c_void) -> i32 {
        -1
    }
    unsafe extern "system" fn add(_: This) -> u32 {
        2
    }
    unsafe extern "system" fn release(this: This) -> u32 {
        note(this, "release");
        // SAFETY: made by `Box::into_raw` and let go only here.
        drop(unsafe { Box::from_raw(this.cast::<Fake>()) });
        0
    }
    unsafe extern "system" fn init(this: This, _: HWND) -> i32 {
        note(this, "init");
        (!fake(this).set.fails).into()
    }
    unsafe extern "system" fn name(_: This, _: *mut c_char) {}
    unsafe extern "system" fn version(_: This) -> i32 {
        1
    }
    unsafe extern "system" fn error(_: This, text: *mut c_char) {
        let said = b"no hardware\0";
        // SAFETY: there is room for 124 letters.
        unsafe { std::ptr::copy_nonoverlapping(said.as_ptr(), text.cast(), said.len()) };
    }
    unsafe extern "system" fn start(this: This) -> i32 {
        note(this, "start");
        let fake = fake(this);
        let go = Arc::new(AtomicBool::new(true));
        let (on, set) = (go.clone(), fake.set.clone());
        let mut halves: Vec<[Told2; 2]> = Vec::new();
        for m in &mut fake.memory {
            halves.push([Told2(m[0].as_mut_ptr()), Told2(m[1].as_mut_ptr())]);
        }
        let bytes = fake.memory[0][0].len();
        let beat = std::thread::spawn(move || {
            let halves = halves;
            let mut half = 0;
            while on.load(SeqCst) {
                (CALLBACKS.switch)(half as i32, 1);
                for (c, h) in halves.iter().enumerate() {
                    // SAFETY: the memory is there until `dispose`, which comes after `stop`.
                    let heard = unsafe { std::slice::from_raw_parts(h[half].0, bytes) };
                    set.heard.lock().unwrap()[c].extend(heard);
                }
                half ^= 1;
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        fake.beat = Some((go, beat));
        0
    }
    struct Told2(*mut u8);
    // SAFETY: see `start`.
    unsafe impl Send for Told2 {}

    unsafe extern "system" fn stop(this: This) -> i32 {
        if let Some((go, beat)) = fake(this).beat.take() {
            note(this, "stop");
            go.store(false, SeqCst);
            beat.join().unwrap();
        }
        0
    }
    unsafe extern "system" fn channels(this: This, ins: *mut i32, outs: *mut i32) -> i32 {
        // SAFETY: both are there, as ASIO says.
        unsafe { (*ins, *outs) = (2, fake(this).set.outs) };
        0
    }
    unsafe extern "system" fn latencies(_: This, ins: *mut i32, outs: *mut i32) -> i32 {
        // SAFETY: as above.
        unsafe { (*ins, *outs) = (SIZE, SIZE) };
        0
    }
    unsafe extern "system" fn sizes(
        this: This,
        a: *mut i32,
        b: *mut i32,
        c: *mut i32,
        d: *mut i32,
    ) -> i32 {
        let size = if fake(this).set.dsd.load(SeqCst) {
            SIZE * 32
        } else {
            SIZE
        };
        // SAFETY: as above.
        unsafe { (*a, *b, *c, *d) = (size, size, size, 0) };
        0
    }
    unsafe extern "system" fn can_rate(this: This, rate: f64) -> i32 {
        if fake(this).set.takes.contains(&(rate as u32)) {
            0
        } else {
            -995
        }
    }
    unsafe extern "system" fn rate(this: This, rate: *mut f64) -> i32 {
        // SAFETY: as above.
        unsafe { *rate = fake(this).set.rate.load(SeqCst).into() };
        0
    }
    unsafe extern "system" fn set_rate(this: This, rate: f64) -> i32 {
        fake(this).set.rate.store(rate as u32, SeqCst);
        0
    }
    unsafe extern "system" fn clocks(_: This, _: *mut c_void, _: *mut i32) -> i32 {
        -1000
    }
    unsafe extern "system" fn set_clock(_: This, _: i32) -> i32 {
        -1000
    }
    unsafe extern "system" fn position(_: This, _: *mut c_void, _: *mut c_void) -> i32 {
        -1000
    }
    unsafe extern "system" fn channel(this: This, about: *mut Channel) -> i32 {
        let set = &fake(this).set;
        // SAFETY: as above.
        unsafe { (*about).kind = if set.dsd.load(SeqCst) { 33 } else { set.kind } };
        0
    }
    unsafe extern "system" fn create(
        this: This,
        all: *mut Buffer,
        count: i32,
        size: i32,
        _: *const Callbacks,
    ) -> i32 {
        note(this, "create");
        let fake = fake(this);
        let bytes = if fake.set.dsd.load(SeqCst) {
            size as usize / 8
        } else {
            size as usize * sample(fake.set.kind).map_or(4, |s| s.2)
        };
        // SAFETY: `count` of them, as ASIO says.
        let all = unsafe { std::slice::from_raw_parts_mut(all, count as usize) };
        fake.memory = all
            .iter()
            .map(|_| [(); 2].map(|_| vec![9; bytes]))
            .collect();
        for (b, m) in all.iter_mut().zip(&mut fake.memory) {
            b.halves = [m[0].as_mut_ptr(), m[1].as_mut_ptr()];
        }
        *fake.set.heard.lock().unwrap() = vec![Vec::new(); count as usize];
        0
    }
    unsafe extern "system" fn dispose(this: This) -> i32 {
        note(this, "dispose");
        fake(this).memory.clear();
        0
    }
    unsafe extern "system" fn control(this: This) -> i32 {
        note(this, "panel");
        0
    }
    unsafe extern "system" fn future(this: This, what: i32, how: *mut c_void) -> i32 {
        let set = &fake(this).set;
        if what != SET_FORMAT || !set.takes.contains(&2_822_400) {
            return -1000;
        }
        // SAFETY: as ASIO says for this question.
        set.dsd
            .store(unsafe { (*how.cast::<IoFormat>()).kind } == 1, SeqCst);
        DONE
    }
    unsafe extern "system" fn ready(_: This) -> i32 {
        0
    }

    static TABLE: Table = Table {
        query,
        add,
        release,
        init,
        name,
        version,
        error,
        start,
        stop,
        channels,
        latencies,
        sizes,
        can_rate,
        rate,
        set_rate,
        clocks,
        set_clock,
        position,
        channel,
        create,
        dispose,
        panel: control,
        future,
        ready,
    };

    fn set(kind: i32, takes: &[u32]) -> Arc<Set> {
        Arc::new(Set {
            kind,
            takes: takes.to_vec(),
            outs: 4,
            fails: false,
            rate: AtomicU32::new(48_000),
            dsd: AtomicBool::new(false),
            heard: Mutex::default(),
            life: Mutex::default(),
        })
    }

    fn open(set: &Arc<Set>, format: PcmFormat) -> Result<(Stream, SignalPath)> {
        let set = set.clone();
        let make = move || {
            let fake = Fake {
                table: &raw const TABLE,
                set,
                beat: None,
                memory: Vec::new(),
            };
            Ok(Box::into_raw(Box::new(fake)).cast())
        };
        let rates = rates(format, super::super::Aim::Own);
        open_with("ASIO: Falso", format, &rates, Box::new(make))
    }

    fn format(rate: u32, bits: u32) -> PcmFormat {
        PcmFormat {
            rate,
            channels: 2,
            bits: Some(bits),
            dsd: None,
        }
    }

    /// Plays `bytes` to the end, as the engine does, and closes the driver.
    fn play(mut stream: Stream, bytes: &[u8]) {
        let frame = stream.frame_bytes();
        let mut left = bytes;
        while !left.is_empty() {
            assert!(!stream.started || stream.port.wait(1000), "it stopped");
            let now = (stream.port.space().unwrap() * frame).min(left.len());
            stream.port.write(&left[..now]).unwrap();
            stream.start().unwrap();
            left = &left[now..];
        }
        stream.port.drain();
        stream.stop();
    }

    /// Samples that use every bit of `bits`, at the top of 32.
    fn samples(bits: u32) -> Vec<i32> {
        let mut x = 0x1234_5678u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x as i32) >> (32 - bits) << (32 - bits)
        };
        (0..9_000).map(|_| next()).collect()
    }

    /// The level at the top from the first sample.
    fn full() -> Level {
        let mut level = Level::default();
        level.aim(1.0, 1);
        level.next();
        level
    }

    #[test]
    fn every_sample_type_brings_the_bits_unchanged() {
        let _one = lock(&ONE);
        for (kind, bits) in [
            (16, 16),
            (17, 24),
            (18, 24),
            (18, 32),
            (19, 24),
            (20, 32),
            (24, 16),
            (26, 20),
            (27, 24),
        ] {
            let set = set(kind, &[44_100]);
            let (mut stream, path) = open(&set, format(44_100, bits)).unwrap();
            assert!(path.bit_perfect(true), "{kind}: {path:?}");
            let sound = samples(bits);
            let mut bytes = Vec::new();
            stream.converter.push(&sound, full().now, &mut bytes);
            play(stream, &bytes);
            let heard = set.heard.lock().unwrap();
            assert_eq!(heard.len(), 2, "only the first two outputs are used");
            for (c, heard) in heard.iter().enumerate() {
                let back: Vec<i32> = match kind {
                    16 => (heard.as_chunks::<2>().0.iter())
                        .map(|s| i32::from_le_bytes([0, 0, s[0], s[1]]))
                        .collect(),
                    17 => (heard.as_chunks::<3>().0.iter())
                        .map(|s| i32::from_le_bytes([0, s[0], s[1], s[2]]))
                        .collect(),
                    20 => (heard.as_chunks::<8>().0.iter())
                        .map(|s| f64::from_le_bytes(*s))
                        .map(|v| (v * 2_147_483_648.0) as i32)
                        .collect(),
                    _ => (heard.as_chunks::<4>().0.iter())
                        .map(|s| i32::from_le_bytes(*s))
                        .map(|v| match kind {
                            19 => (f64::from(f32::from_bits(v as u32)) * 2_147_483_648.0) as i32,
                            24 => v << 16,
                            26 => v << 12,
                            27 => v << 8,
                            _ => v,
                        })
                        .collect(),
                };
                let wanted: Vec<i32> = sound.iter().skip(c).step_by(2).copied().collect();
                assert_eq!(back[..wanted.len()], wanted, "{kind}, channel {c}");
                assert!(
                    back[wanted.len()..].iter().all(|&s| s == 0),
                    "{kind}: noise"
                );
            }
        }
    }

    #[test]
    fn the_driver_is_opened_played_and_let_go_in_order() {
        let _one = lock(&ONE);
        let set = set(18, &[48_000, 88_200]);
        // It does not take 44.1 kHz: the next best is asked for.
        let (stream, path) = open(&set, format(44_100, 16)).unwrap();
        assert_eq!((path.out_rate, stream.rate), (88_200, 88_200));
        assert_eq!(set.rate.load(SeqCst), 88_200);
        assert!(stream.exclusive && path.exclusive);
        assert!(plays() && panel());
        play(stream, &[0; 8 * 1000]);
        assert!(!plays() && !panel());
        let life = set.life.lock().unwrap().clone();
        let wanted = [
            "init", "create", "panel", "start", "stop", "dispose", "release",
        ];
        assert_eq!(life, wanted);
    }

    #[test]
    fn a_driver_without_its_dac_says_so_and_is_let_go() {
        let _one = lock(&ONE);
        let mut broken = set(18, &[44_100]);
        Arc::get_mut(&mut broken).unwrap().fails = true;
        let error = open(&broken, format(44_100, 16)).err().unwrap();
        let said = error.downcast_ref::<Trouble>().unwrap().to_string();
        assert_eq!(said, "ele não abriu (no hardware)");
        assert!(open(&set(2, &[44_100]), format(44_100, 16)).is_err());
        assert!(open(&set(18, &[]), format(44_100, 16)).is_err());
        // After all of that, one that works is not kept out.
        assert!(open(&set(18, &[44_100]), format(44_100, 16)).is_ok());
        assert_eq!(broken.life.lock().unwrap()[..], ["init", "release"]);
    }

    #[test]
    fn a_driver_that_asks_for_it_is_opened_again() {
        let _one = lock(&ONE);
        let set = set(18, &[44_100]);
        let (stream, _) = open(&set, format(44_100, 16)).unwrap();
        assert!(stream.port.space().is_ok());
        // The same rate is no news.
        (CALLBACKS.rate)(44_100.0);
        assert!(stream.port.space().is_ok());
        assert_eq!((CALLBACKS.message)(1, 3, null_mut(), null_mut()), 1);
        (CALLBACKS.message)(3, 0, null_mut(), null_mut());
        assert!(stream.port.wait(0) && stream.port.space().is_err());
        drop(stream);
        let (stream, _) = open(&set, format(44_100, 16)).unwrap();
        assert!(stream.port.space().is_ok());
    }

    #[test]
    fn dsd_goes_out_plain_or_in_dop_and_never_changed() {
        let _one = lock(&ONE);
        let mut dsd = PcmFormat {
            rate: 88_200,
            channels: 2,
            bits: Some(32),
            dsd: Some(Way::Native),
        };
        let takes = [2_822_400, 176_400];
        let plain = set(18, &takes);
        let (stream, path) = open(&plain, dsd).unwrap();
        assert_eq!(
            (path.out_rate, plain.rate.load(SeqCst)),
            (88_200, 2_822_400)
        );
        let sound = samples(32);
        let mut bytes = Vec::new();
        stream.converter.raw(&sound, Way::Native, &mut bytes);
        play(stream, &bytes);
        let heard = plain.heard.lock().unwrap()[1].clone();
        let wanted: Vec<u8> = (sound.iter().skip(1).step_by(2))
            .flat_map(|s| s.to_be_bytes())
            .collect();
        assert_eq!(heard[..wanted.len()], wanted);
        assert!(
            heard[wanted.len()..]
                .iter()
                .all(|&b| b == crate::dsd::SILENCE)
        );
        assert!(!plain.dsd.load(SeqCst), "it was left in DSD");
        // A driver without it says no, and the next way is tried.
        assert!(open(&set(18, &[176_400]), dsd).is_err());
        (dsd.dsd, dsd.rate, dsd.bits) = (Some(Way::Dop), 176_400, Some(24));
        assert!(open(&set(18, &takes), dsd).is_ok());
        assert!(open(&set(27, &takes), dsd).is_ok());
        assert!(open(&set(16, &takes), dsd).is_err(), "DoP lost its marks");
        assert!(open(&set(19, &takes), dsd).is_err());
    }

    #[test]
    fn a_class_is_read_from_the_registry_text() {
        let class = class_of("{00000000-0000-0000-c000-000000000046}").unwrap();
        assert_eq!(class.data4[7], 0x46);
        assert!(class_of("nada").is_none());
        // Whatever is installed here, its ids lead back to a class.
        for d in drivers() {
            assert!(d.id.strip_prefix(ASIO).and_then(class_of).is_some());
        }
    }
}
