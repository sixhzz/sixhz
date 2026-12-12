//! The kernel's side of a USB device, `usbfs`, as Android hands it over in a file descriptor. The
//! numbers and structures are those of `linux/usbdevice_fs.h` for a 64-bit kernel.
//!
//! The kernel copies what goes out when a transfer is submitted, and writes into the memory of a
//! transfer only inside the call that reaps it. Each transfer lives in a box of its own that is
//! freed only after it was reaped. One that never comes back is leaked, so no way out of here, an
//! error, an unplugged DAC or a panic, can free memory that the kernel still knows.

use super::desc::Speed;
use super::{Ask, Packet, Transfer, Usb};
use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_uint, c_void};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

/// `struct usbdevfs_ctrltransfer`
#[repr(C)]
struct ControlTransfer {
    kind: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut c_void,
}

/// `struct usbdevfs_setinterface`
#[repr(C)]
struct SetInterface {
    interface: c_uint,
    setting: c_uint,
}

/// `struct usbdevfs_getdriver`
#[repr(C)]
struct GetDriver {
    interface: c_uint,
    driver: [u8; 256],
}

/// `struct usbdevfs_disconnect_claim`
#[repr(C)]
struct DisconnectClaim {
    interface: c_uint,
    flags: c_uint,
    driver: [u8; 256],
}

/// `struct usbdevfs_ioctl`
#[repr(C)]
struct Inner {
    interface: c_int,
    code: c_int,
    data: *mut c_void,
}

/// `struct usbdevfs_iso_packet_desc`
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IsoPacket {
    length: c_uint,
    actual: c_uint,
    status: c_uint,
}

/// `struct usbdevfs_urb`, without the packets that follow it.
#[repr(C)]
struct Urb {
    kind: u8,
    endpoint: u8,
    status: c_int,
    flags: c_uint,
    buffer: *mut c_void,
    buffer_length: c_int,
    actual_length: c_int,
    start_frame: c_int,
    packets: c_int,
    error_count: c_int,
    signal: c_uint,
    context: *mut c_void,
}

/// The most packets the kernel takes in one transfer.
const PACKETS: usize = 128;

/// A transfer in the hands of the kernel: the structure, the packets right after it, and the sound.
#[repr(C)]
struct Flight {
    urb: Urb,
    packets: [IsoPacket; PACKETS],
    data: Vec<u8>,
}

const _: () = {
    assert!(size_of::<usize>() == 8, "the numbers below are for 64 bits");
    assert!(size_of::<ControlTransfer>() == 24);
    assert!(offset_of!(ControlTransfer, timeout) == 8);
    assert!(offset_of!(ControlTransfer, data) == 16);
    assert!(size_of::<SetInterface>() == 8);
    assert!(size_of::<GetDriver>() == 260);
    assert!(size_of::<DisconnectClaim>() == 264);
    assert!(size_of::<Inner>() == 16);
    assert!(offset_of!(Inner, data) == 8);
    assert!(size_of::<IsoPacket>() == 12);
    assert!(size_of::<Urb>() == 56);
    assert!(offset_of!(Urb, status) == 4);
    assert!(offset_of!(Urb, buffer) == 16);
    assert!(offset_of!(Urb, buffer_length) == 24);
    assert!(offset_of!(Urb, packets) == 36);
    assert!(offset_of!(Urb, signal) == 44);
    assert!(offset_of!(Urb, context) == 48);
    assert!(offset_of!(Flight, packets) == size_of::<Urb>());
};

/// The number of a request, as `_IOC` builds it: 1 for `_IOW`, 2 for `_IOR` and 3 for `_IOWR`.
const fn code(way: u32, number: u32, size: usize) -> c_int {
    (way << 30 | (size as u32) << 16 | (b'U' as u32) << 8 | number) as c_int
}

const CONTROL: c_int = code(3, 0, size_of::<ControlTransfer>());
const SET_INTERFACE: c_int = code(2, 4, size_of::<SetInterface>());
const GET_DRIVER: c_int = code(1, 8, size_of::<GetDriver>());
const SUBMIT: c_int = code(2, 10, size_of::<Urb>());
const DISCARD: c_int = code(0, 11, 0);
const REAP_NO_DELAY: c_int = code(1, 13, size_of::<*mut c_void>());
const CLAIM: c_int = code(2, 15, size_of::<c_uint>());
const RELEASE: c_int = code(2, 16, size_of::<c_uint>());
const IOCTL: c_int = code(3, 18, size_of::<Inner>());
const DISCONNECT: c_int = code(0, 22, 0);
const CONNECT: c_int = code(0, 23, 0);
const DISCONNECT_CLAIM: c_int = code(2, 27, size_of::<DisconnectClaim>());
const GET_SPEED: c_int = code(0, 31, 0);

// Two of them written out, so that a slip in `code` does not go unnoticed.
const _: () = assert!(CONTROL as u32 == 0xC018_5500 && SUBMIT as u32 == 0x8038_550A);

const ISO: u8 = 0;
const ISO_ASAP: c_uint = 2;
/// Leaves the interface to a program that has it.
const EXCEPT_DRIVER: c_uint = 2;

const TIMEOUT_MS: u32 = 1000;
/// The priority Android gives to its own threads that play sound.
const URGENT: c_int = -19;

pub struct Device {
    file: File,
    /// Transfers the kernel has. Each is a `Box` turned into a pointer.
    flying: RefCell<Vec<*mut Flight>>,
    /// The priority of the thread before, while transfers are made.
    priority: Cell<Option<c_int>>,
}

impl Device {
    /// `fd` is that of an opened `UsbDeviceConnection`, or a copy of it.
    pub fn new(fd: OwnedFd) -> Device {
        Device {
            file: fd.into(),
            flying: RefCell::default(),
            priority: Cell::new(None),
        }
    }

    /// # Safety
    /// `data` is what the kernel expects for `request`: null for those without a structure, or
    /// valid for reads and writes of that structure, and of all it points at, during the call.
    unsafe fn ask(&self, request: c_int, data: *mut c_void) -> io::Result<c_int> {
        // SAFETY: the descriptor is open while `file` is, and the caller answers for `data`.
        let done = unsafe { libc::ioctl(self.file.as_raw_fd(), request, data) };
        if done < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(done)
    }

    /// A request with a structure that points at nothing else.
    fn tell<T>(&self, request: c_int, data: &mut T) -> io::Result<c_int> {
        // SAFETY: `data` is valid for the call, and each use below gives the structure of the
        // request, whose size is also in the number.
        unsafe { self.ask(request, std::ptr::from_mut(data).cast()) }
    }

    /// A request to the driver of an interface.
    fn driver(&self, interface: u8, code: c_int) -> io::Result<c_int> {
        let mut inner = Inner {
            interface: interface.into(),
            code,
            data: std::ptr::null_mut(),
        };
        self.tell(IOCTL, &mut inner)
    }

    /// Takes a finished transfer out of the kernel.
    fn reap_one(&self) -> io::Result<Option<Transfer>> {
        let mut done: *mut Flight = std::ptr::null_mut();
        // SAFETY: the kernel writes one pointer into `done`. It also fills in the finished
        // transfer, whose box is still in `flying` and so has not been freed.
        let answer = unsafe { self.ask(REAP_NO_DELAY, (&raw mut done).cast()) };
        match answer {
            Ok(_) => {}
            // Nothing is ready: EAGAIN.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut flying = self.flying.borrow_mut();
        let Some(at) = flying.iter().position(|&f| f == done) else {
            return Ok(None);
        };
        let flight = flying.swap_remove(at);
        // SAFETY: it came from `Box::into_raw` in `submit`, it is out of `flying`, so this happens
        // once, and the kernel forgot it when it was reaped.
        let flight = unsafe { Box::from_raw(flight) };
        let count = (flight.urb.packets as usize).min(PACKETS);
        let packets = flight.packets[..count].iter().map(|p| Packet {
            length: p.length,
            actual: p.actual,
            status: p.status as i32,
        });
        Ok(Some(Transfer {
            endpoint: flight.urb.endpoint,
            packets: packets.collect(),
            data: flight.data,
        }))
    }
}

impl Usb for Device {
    fn descriptors(&self) -> io::Result<Vec<u8>> {
        let mut all = Vec::new();
        let mut part = [0; 4096];
        // Far more than any DAC has.
        while all.len() < 1 << 16 {
            match self.file.read_at(&mut part, all.len() as u64)? {
                0 => break,
                n => all.extend_from_slice(&part[..n]),
            }
        }
        Ok(all)
    }

    fn speed(&self) -> Option<Speed> {
        // SAFETY: this request takes nothing.
        match unsafe { self.ask(GET_SPEED, std::ptr::null_mut()) }.ok()? {
            1 | 2 => Some(Speed::Full),
            3 => Some(Speed::High),
            5.. => Some(Speed::Super),
            _ => None,
        }
    }

    fn control(&self, ask: Ask, data: &mut [u8]) -> io::Result<usize> {
        let mut transfer = ControlTransfer {
            kind: ask.kind,
            request: ask.request,
            value: ask.value,
            index: ask.index,
            length: u16::try_from(data.len()).map_err(io::Error::other)?,
            timeout: TIMEOUT_MS,
            data: data.as_mut_ptr().cast(),
        };
        // SAFETY: the structure is that of the request, and points at `data`, which is as long as
        // it says and borrowed for the call. The kernel waits for the answer before it returns.
        let done = unsafe { self.ask(CONTROL, (&raw mut transfer).cast()) }?;
        Ok(done as usize)
    }

    fn take(&self, interface: u8) -> io::Result<bool> {
        let mut now = GetDriver {
            interface: interface.into(),
            driver: [0; 256],
        };
        let had = self.tell(GET_DRIVER, &mut now).is_ok();
        let ours = now.driver.starts_with(b"usbfs\0");
        let mut claim = DisconnectClaim {
            interface: interface.into(),
            flags: EXCEPT_DRIVER,
            driver: [0; 256],
        };
        claim.driver[..5].copy_from_slice(b"usbfs");
        match self.tell(DISCONNECT_CLAIM, &mut claim) {
            Ok(_) => return Ok(had && !ours),
            // Another program has it, or the device is gone.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EBUSY | libc::ENODEV)) => {
                return Err(e);
            }
            Err(_) => {}
        }
        // A kernel without that request: the same in two steps.
        if had && !ours {
            self.driver(interface, DISCONNECT)?;
        }
        self.tell(CLAIM, &mut c_uint::from(interface))?;
        Ok(had && !ours)
    }

    fn release(&self, interface: u8) {
        let _ = self.tell(RELEASE, &mut c_uint::from(interface));
    }

    fn attach(&self, interface: u8) {
        match self.driver(interface, CONNECT) {
            Ok(_) => {}
            // The driver got it together with the first one, or there is nothing to give back.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EBUSY | libc::ENODEV)) => {}
            Err(e) => crate::log::write(&format!("Android did not take the DAC back: {e}")),
        }
    }

    fn select(&self, interface: u8, setting: u8) -> io::Result<()> {
        let mut to = SetInterface {
            interface: interface.into(),
            setting: setting.into(),
        };
        self.tell(SET_INTERFACE, &mut to).map(drop)
    }

    fn submit(&self, transfer: Transfer) -> io::Result<()> {
        let count = transfer.packets.len();
        let bytes: usize = transfer.packets.iter().map(|p| p.length as usize).sum();
        // The kernel trusts these numbers with the memory of this process.
        if count > PACKETS || bytes > transfer.data.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.priority.get().is_none() {
            // SAFETY: both take and give plain numbers, for the calling thread.
            let before = unsafe {
                let before = libc::getpriority(libc::PRIO_PROCESS, 0);
                libc::setpriority(libc::PRIO_PROCESS, 0, URGENT);
                before
            };
            self.priority.set(Some(before));
        }
        let mut flight = Box::new(Flight {
            urb: Urb {
                kind: ISO,
                endpoint: transfer.endpoint,
                status: 0,
                flags: ISO_ASAP,
                buffer: std::ptr::null_mut(),
                buffer_length: bytes as c_int,
                actual_length: 0,
                start_frame: 0,
                packets: count as c_int,
                error_count: 0,
                signal: 0,
                context: std::ptr::null_mut(),
            },
            packets: [IsoPacket::default(); PACKETS],
            data: transfer.data,
        });
        for (to, from) in flight.packets.iter_mut().zip(&transfer.packets) {
            to.length = from.length;
        }
        // The bytes of a vector stay where they are when the vector itself moves.
        flight.urb.buffer = flight.data.as_mut_ptr().cast();
        let flight = Box::into_raw(flight);
        // SAFETY: `flight` begins with the structure, the packets follow it as the kernel expects,
        // and its buffer holds the bytes of all of them. All of it lives until it is reaped.
        match unsafe { self.ask(SUBMIT, flight.cast()) } {
            Ok(_) => {
                self.flying.borrow_mut().push(flight);
                Ok(())
            }
            Err(e) => {
                // SAFETY: it came from `Box::into_raw` just above, and the kernel refused it.
                drop(unsafe { Box::from_raw(flight) });
                Err(e)
            }
        }
    }

    fn reap(&self) -> io::Result<Option<Transfer>> {
        self.reap_one()
    }

    fn cancel(&self) {
        for &flight in self.flying.borrow().iter() {
            // SAFETY: the kernel only compares the pointer with those it has. One that is done
            // already gives an error, and is reaped below all the same.
            let _ = unsafe { self.ask(DISCARD, flight.cast()) };
        }
        let end = Instant::now() + Duration::from_millis(500);
        while !self.flying.borrow().is_empty() && Instant::now() < end {
            match self.reap_one() {
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(1)),
                // Unplugged: the kernel ends them by itself.
                Err(_) => break,
            }
        }
        // What did not come back is left where it is, for ever: see the top of this file.
        let lost = self.flying.take().len();
        if lost > 0 {
            crate::log::write(&format!("{lost} USB transfers did not come back"));
        }
        if let Some(before) = self.priority.take() {
            // SAFETY: plain numbers, for the calling thread.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, before) };
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Before the file is closed.
        self.cancel();
    }
}
