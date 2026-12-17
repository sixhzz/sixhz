//! The engine's output on Android: one AAudio stream in shared mode, through the mixer of Android,
//! which may resample, to the output that Android or the listener chose. Only a USB DAC can do
//! without it: see [`direct`]. A part of [`crate::output`], so that it fills the same [`Stream`] as
//! WASAPI does.

use super::*;
use crate::outs::Drops;
use ndk::audio::{
    AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode, AudioStream,
    AudioStreamBuilder, AudioStreamState,
};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::AtomicI32;

/// Android chooses where the sound goes, the speaker, headphones or Bluetooth.
const PHONE: &str = "android";
/// `AAUDIO_UNSPECIFIED`, for the same.
const ANYWHERE: i32 = 0;
/// A quarter of a second is kept in the stream: enough for a busy phone, little enough for the
/// volume and the equalizer to follow at once.
const BUFFER_PARTS: u32 = 4;
const NANOS_PER_MS: i64 = 1_000_000;
/// Between looks for more audio while the stream has none.
const DRY: Duration = Duration::from_millis(5);

/// The output the stream really goes to, as Android numbers them, 0 when it does not say or nothing
/// plays. Android may ignore the one asked for, and moves the sound when something is plugged in.
static ROUTED: AtomicI32 = AtomicI32::new(0);

pub fn routed() -> i32 {
    ROUTED.load(Relaxed)
}

fn now_goes_to(output: i32) {
    if ROUTED.swap(output, Relaxed) != output {
        crate::bridge::rerouted();
    }
}

/// Runs for the life of the app on its own thread.
pub fn run(control: Control, chunks: Receiver<Chunk>) {
    let shared = control.shared.clone();
    crate::usb::follow(shared.clone());
    let phone = Phone {
        dac: direct::Direct::new(shared, Box::new(crate::usb::Android)),
        was_direct: RefCell::default(),
        drops: Rc::default(),
    };
    let mut engine = Engine::new(control, chunks, Box::new(phone));
    while !engine.shared.quit.load(Relaxed) {
        engine.turn();
    }
    engine.close();
}

struct Phone {
    /// The outputs whose id begins with [`USB`]: a DAC without the mixer of Android.
    dac: direct::Direct,
    /// The DAC that played last, until the mixer plays again.
    was_direct: RefCell<Option<String>>,
    /// The outputs of Android that take the sound away at once.
    drops: Rc<Cell<Drops>>,
}

impl Devices for Phone {
    fn default_id(&self) -> Option<String> {
        Some(PHONE.into())
    }

    /// Android is asked each time: this is wanted only after something came, went or failed.
    fn is_active(&self, id: &str) -> bool {
        if id.starts_with(USB) {
            return self.dac.is_active(id);
        }
        match number(id) {
            Some(n) => crate::bridge::outputs().iter().any(|o| o.id == n),
            None => true,
        }
    }

    fn shared_takes_rates(&self) -> bool {
        true
    }

    fn ready(&self, id: &str) {
        if id.starts_with(USB) {
            self.dac.ready(id);
        }
    }

    fn rest(&self) {
        self.dac.rest();
    }

    fn open(
        &self,
        id: &str,
        format: PcmFormat,
        _: bool,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath)> {
        if id.starts_with(USB) {
            self.was_direct.replace(Some(id.into()));
            return self.dac.open(id, format, wide, rates);
        }
        if format.is_raw() {
            // The mixer would make noise of it.
            return Err(anyhow!("o mixer do Android não leva DSD"));
        }
        if let Some(dac) = self.was_direct.take() {
            crate::usb::went_back(&dac);
        }
        // With the answer the engine moves there by itself.
        let waits = crate::usb::ask_for_chosen();
        let output = number(id);
        let asked = match output {
            Some(n) if self.refuses(n) => Err(anyhow!("o som caía logo ao começar")),
            _ => open_first(format, rates, output),
        };
        let (opened, fallback) = match asked {
            // It is there and Android refuses it: the music goes on where Android sends it, and
            // the screens say so. One that was just unplugged is an error, not the speaker.
            Err(e) if output.is_some() && self.is_active(id) => {
                crate::log::write(&format!("Android refused the output {id}: {e:#}"));
                (open_first(format, rates, None)?, Some(format!("{e:#}")))
            }
            opened => (opened?, None),
        };
        let (stream, layout, rate, channels) = opened;
        let bits = match layout {
            Layout::Float32 => 32,
            Layout::Int { valid, .. } => valid,
        };
        let path = SignalPath {
            device: "Celular".into(),
            source: format,
            exclusive: false,
            out_bits: bits,
            out_rate: rate,
            out_channels: channels,
            fallback: if waits {
                Some(direct::Trouble::NotAllowed.to_string())
            } else {
                fallback.clone()
            },
        };
        let watch = Watch {
            output: output.filter(|_| fallback.is_none()),
            opened: Instant::now(),
            drops: self.drops.clone(),
        };
        let mut stream = finish(
            stream,
            PcmFormat { rate, ..format },
            layout,
            channels,
            watch,
        );
        stream.format = format;
        // It is tried again with another track.
        stream.fallback = fallback.is_some();
        Ok((stream, path))
    }
}

impl Phone {
    fn refuses(&self, output: i32) -> bool {
        let mut drops = self.drops.get();
        let refused = drops.refuses(output);
        self.drops.set(drops);
        refused
    }
}

/// Remembers for the next stream that this one was lost.
struct Watch {
    /// The output the listener chose, if this stream goes there.
    output: Option<i32>,
    opened: Instant,
    drops: Rc<Cell<Drops>>,
}

impl Watch {
    fn lost(&self) {
        if let Some(output) = self.output {
            let mut drops = self.drops.get();
            drops.lost(output, self.opened.elapsed());
            self.drops.set(drops);
        }
    }
}

/// The output of Android in an id like `out:29`.
fn number(id: &str) -> Option<i32> {
    id.strip_prefix(crate::outs::PREFIX)?.parse().ok()
}

/// The first of `rates` that Android takes, with the first error when it takes none. A file with
/// many channels that Android refuses goes out with two.
fn open_first(
    format: PcmFormat,
    rates: &[u32],
    output: Option<i32>,
) -> Result<(AudioStream, Layout, u32, u16)> {
    let opened = open_with(format, rates, output);
    if opened.is_ok() || format.channels <= 2 {
        return opened;
    }
    let channels = 2;
    open_with(PcmFormat { channels, ..format }, rates, output)
}

fn open_with(
    format: PcmFormat,
    rates: &[u32],
    output: Option<i32>,
) -> Result<(AudioStream, Layout, u32, u16)> {
    // Floats keep every bit of a 24-bit file; an old phone that refuses them gets 16 bits.
    let ints = Layout::Int {
        store: 16,
        valid: 16,
    };
    let kinds = [
        (AudioFormat::PCM_Float, Layout::Float32),
        (AudioFormat::PCM_I16, ints),
    ];
    let mut first = None;
    for &rate in rates {
        for (kind, layout) in kinds {
            let refused = match open_stream(PcmFormat { rate, ..format }, kind, output) {
                Ok(s) if u32::try_from(s.sample_rate()) == Ok(rate) => {
                    return Ok((s, layout, rate, format.channels));
                }
                Ok(_) => anyhow!("o Android não aceitou {} kHz", khz(rate)),
                Err(e) => e,
            };
            first.get_or_insert(refused);
        }
    }
    Err(first.unwrap_or_else(|| anyhow!("nenhuma taxa serve")))
}

fn open_stream(format: PcmFormat, kind: AudioFormat, output: Option<i32>) -> Result<AudioStream> {
    let wanted = (format.rate / BUFFER_PARTS) as i32;
    let stream = AudioStreamBuilder::new()?
        .device_id(output.unwrap_or(ANYWHERE))
        .direction(AudioDirection::Output)
        .sharing_mode(AudioSharingMode::Shared)
        // Large buffers and fewer wake-ups: music needs no low latency, and the battery lasts.
        .performance_mode(AudioPerformanceMode::PowerSaving)
        .sample_rate(format.rate as i32)
        .channel_count(i32::from(format.channels))
        .format(kind)
        // Without this a phone may give a buffer of a few milliseconds.
        .buffer_capacity_in_frames(2 * wanted)
        .open_stream()?;
    let _ = stream.set_buffer_size_in_frames(wanted.min(stream.buffer_capacity_in_frames()));
    Ok(stream)
}

fn finish(
    stream: AudioStream,
    format: PcmFormat,
    layout: Layout,
    channels: u16,
    watch: Watch,
) -> Stream {
    let frame_bytes = layout.bytes() * usize::from(channels);
    let port = Aaudio {
        stream,
        frame_bytes,
        rate: format.rate,
        pace: RefCell::default(),
        watch,
    };
    Stream {
        port: Box::new(port),
        format,
        rate: format.rate,
        resampler: None,
        converter: Converter::new(layout, format, format.rate, channels),
        exclusive: false,
        fallback: false,
        wide: false,
        started: false,
    }
}

/// The frames a write took. AAudio answers with their number, and ndk 0.9 gives every answer but
/// zero as an error, the good ones too; only the negative ones are errors.
fn accepted(answer: ndk::audio::Result<u32>) -> Result<u32> {
    answer.or_else(|e| match i32::from(e) {
        frames @ 1.. => Ok(frames.unsigned_abs()),
        _ => Err(e.into()),
    })
}

struct Aaudio {
    stream: AudioStream,
    frame_bytes: usize,
    rate: u32,
    pace: RefCell<Pace>,
    watch: Watch,
}

impl Aaudio {
    fn size(&self) -> usize {
        usize::try_from(self.stream.buffer_size_in_frames()).unwrap_or(0)
    }
}

impl Drop for Aaudio {
    fn drop(&mut self) {
        now_goes_to(ANYWHERE);
    }
}

impl Port for Aaudio {
    /// Sleeps until half the buffer is free, or any of it while the mixer waits for a full one.
    /// False only when a full buffer stays full.
    fn wait(&self, ms: u32) -> bool {
        let end = Instant::now() + Duration::from_millis(ms.into());
        // Some versions of Android know it only once the sound flows.
        now_goes_to(self.stream.device_id());
        let mut pace = self.pace.borrow_mut();
        loop {
            // Some versions of Android notice that a stream began only when asked.
            if self.stream.state() == AudioStreamState::Starting {
                let _ = self
                    .stream
                    .wait_for_state_change(AudioStreamState::Starting, 0);
            }
            let (size, free) = (self.size(), self.space().unwrap_or(0));
            let now = Instant::now();
            pace.see(self.stream.frames_read(), now);
            if pace.wants(free, size, now) {
                if free == size || pace.still(now) {
                    // There may be no audio yet: do not ask for it without a rest.
                    std::thread::sleep(DRY);
                }
                return true;
            }
            if now >= end {
                self.watch.lost();
                return false;
            }
            let half = size / 2;
            let missing = half.saturating_sub(free) as u64 * 1000 / u64::from(self.rate.max(1));
            std::thread::sleep(Duration::from_millis(missing.max(2)).min(end - now));
        }
    }

    fn space(&self) -> Result<usize> {
        Ok(self.size().saturating_sub(self.pending() as usize))
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut left = bytes;
        while left.len() >= self.frame_bytes {
            let frames = (left.len() / self.frame_bytes) as i32;
            // SAFETY: `left` holds at least `frames` whole frames and outlives the call.
            let written = unsafe {
                self.stream
                    .write(left.as_ptr().cast::<c_void>(), frames, 1000 * NANOS_PER_MS)
            };
            let written = accepted(written).inspect_err(|_| self.watch.lost())?;
            if written == 0 {
                return Err(anyhow!("o som do celular parou de responder"));
            }
            left = &left[written as usize * self.frame_bytes..];
        }
        Ok(())
    }

    fn pending(&self) -> u64 {
        let pending = self.stream.frames_written() - self.stream.frames_read();
        pending.max(0) as u64
    }

    fn start(&self) -> Result<()> {
        self.pace.borrow_mut().started(self.stream.frames_read());
        Ok(self.stream.request_start()?)
    }

    /// The mixer leaves a part smaller than it reads at once, and all of a sound too short to fill
    /// the buffer. Silence after the last samples pushes them out.
    fn drain(&self) {
        let last = self.stream.frames_written();
        if self.stream.frames_read() >= last {
            return;
        }
        let silence = vec![0; self.space().unwrap_or(0) * self.frame_bytes];
        let _ = self.write(&silence);
        for _ in 0..100 {
            if self.stream.frames_read() >= last {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Pausing and flushing keeps the stream for the next play, without what was in it.
    fn stop(&self) {
        if self.stream.request_pause().is_ok() {
            let _ =
                (self.stream).wait_for_state_change(AudioStreamState::Pausing, 200 * NANOS_PER_MS);
        }
        let _ = self.stream.request_flush();
    }
}
