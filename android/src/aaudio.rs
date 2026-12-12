//! The engine's output on Android: one AAudio stream in shared mode, through the mixer of Android,
//! which may resample. Only a USB DAC can do without it: see [`direct`]. A part of
//! [`crate::output`], so that it fills the same [`Stream`] as WASAPI does.

use super::*;
use ndk::audio::{
    AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode, AudioStream,
    AudioStreamBuilder, AudioStreamState,
};
use std::cell::RefCell;
use std::ffi::c_void;

/// Android chooses where the sound goes, the speaker, headphones or Bluetooth: one device here.
const PHONE: &str = "android";
/// A quarter of a second is kept in the stream: enough for a busy phone, little enough for the
/// volume and the equalizer to follow at once.
const BUFFER_PARTS: u32 = 4;
const NANOS_PER_MS: i64 = 1_000_000;
/// Between looks for more audio while the stream has none.
const DRY: Duration = Duration::from_millis(5);

/// Runs for the life of the app on its own thread.
pub fn run(control: Control, chunks: Receiver<Chunk>) {
    let shared = control.shared.clone();
    crate::usb::follow(shared.clone());
    let phone = Phone {
        dac: direct::Direct::new(shared, Box::new(crate::usb::Android)),
        was_direct: RefCell::default(),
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
}

impl Devices for Phone {
    fn default_id(&self) -> Option<String> {
        Some(PHONE.into())
    }

    fn is_active(&self, id: &str) -> bool {
        !id.starts_with(USB) || self.dac.is_active(id)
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
        if let Some(dac) = self.was_direct.take() {
            crate::usb::went_back(&dac);
        }
        // With the answer the engine moves there by itself.
        let waits = crate::usb::ask_for_chosen();
        // Floats keep every bit of a 24-bit file; an old phone that refuses them gets 16 bits.
        let (stream, layout) = match open_stream(format, AudioFormat::PCM_Float) {
            Ok(stream) => (stream, Layout::Float32),
            Err(_) => (
                open_stream(format, AudioFormat::PCM_I16)?,
                Layout::Int {
                    store: 16,
                    valid: 16,
                },
            ),
        };
        let rate = u32::try_from(stream.sample_rate()).unwrap_or(0);
        if rate != format.rate {
            return Err(anyhow!("o Android não aceitou {} kHz", khz(format.rate)));
        }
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
            fallback: waits.then(|| direct::Trouble::NotAllowed.to_string()),
        };
        Ok((finish(stream, format, layout), path))
    }
}

fn open_stream(format: PcmFormat, kind: AudioFormat) -> Result<AudioStream> {
    let wanted = (format.rate / BUFFER_PARTS) as i32;
    let stream = AudioStreamBuilder::new()?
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

fn finish(stream: AudioStream, format: PcmFormat, layout: Layout) -> Stream {
    let frame_bytes = layout.bytes() * format.channels as usize;
    let port = Aaudio {
        stream,
        frame_bytes,
        rate: format.rate,
        pace: RefCell::default(),
    };
    Stream {
        port: Box::new(port),
        format,
        rate: format.rate,
        resampler: None,
        converter: Converter {
            layout,
            source_bits: format.bits.unwrap_or(24),
            equalized: false,
            rng: 0x9E37_79B9,
            copies: 1,
            probe: Probe::new(format.rate, format.channels),
        },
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
}

impl Aaudio {
    fn size(&self) -> usize {
        usize::try_from(self.stream.buffer_size_in_frames()).unwrap_or(0)
    }
}

impl Port for Aaudio {
    /// Sleeps until half the buffer is free, or any of it while the mixer waits for a full one.
    /// False only when a full buffer stays full.
    fn wait(&self, ms: u32) -> bool {
        let end = Instant::now() + Duration::from_millis(ms.into());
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
            let written = accepted(written)?;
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
