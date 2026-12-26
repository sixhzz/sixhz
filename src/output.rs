//! Plays PCM through WASAPI, in exclusive mode (straight to the DAC) or shared mode (through the
//! Windows mixer, which resamples when needed). In exclusive mode a rate the device refuses is
//! resampled here, on this thread: only it learns which rates the device takes, when it opens.
//!
//! On Android the same engine plays through AAudio, which always goes through the mixer of
//! Android, and straight to a USB DAC; those parts are in `android/src/aaudio.rs` and `usb_dac.rs`.

use crate::crossfeed::Crossfeed;
use crate::decode::PcmFormat;
use crate::dsd::{self, Way};
use crate::eq::{Equalizer, Processor};
use crate::meter::Probe;
use crate::player::{Chunk, Control, Shared, Status};
use crate::resample::{self, Resampler};
use crate::shape::{Dither, Shaping};
#[cfg(windows)]
use crate::speakers;
use crate::speakers::Aligner;
use anyhow::{Result, anyhow};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::Ordering::AcqRel;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};
#[cfg(windows)]
use wasapi::{
    AudioClient, AudioRenderClient, Device, DeviceEnumerator, DeviceEventCallbacks,
    DeviceEventRegistration, DeviceState, Direction, Handle, SampleType, StreamMode, WasapiError,
    WaveFormat, calculate_period_100ns,
};

#[cfg(target_os = "android")]
#[path = "../android/src/aaudio.rs"]
mod aaudio;
#[cfg(target_os = "android")]
pub use aaudio::{routed, run};
/// The driver of a DAC, without Windows on the way.
#[cfg(windows)]
#[path = "asio.rs"]
pub mod asio;
/// A USB DAC without the mixer of Android. Built here to be tested with a simulated one.
#[cfg(any(test, target_os = "android"))]
#[path = "../android/src/usb_dac.rs"]
pub mod direct;

/// The mixer of the system, which every sound goes through outside exclusive mode.
const MIXER: &str = if cfg!(target_os = "android") {
    "Mixer do Android"
} else {
    "Mixer do Windows"
};
const MIXER_NOTE: &str = if cfg!(target_os = "android") {
    "o Android pode reamostrar e alterar o som"
} else {
    "o Windows pode alterar o som"
};
/// The sound without a mixer: its stage of the signal path and what it says.
const DIRECT: (&str, &str) = if cfg!(target_os = "android") {
    (
        "Direto no DAC",
        "Direto ao DAC pelo USB, sem o mixer do Android",
    )
} else {
    (
        "Modo exclusivo",
        "Direto ao dispositivo, sem o mixer do Windows",
    )
};

/// Begins the id of a USB DAC that the app drives by itself, on Android: `usb:20b1:3086`.
pub const USB: &str = "usb:";
/// Begins the id of an ASIO driver on the PC, before its class: `asio:{...}`.
pub const ASIO: &str = "asio:";

/// True for an output whose only volume is the one of the app: nothing of the system turns it
/// down on the way. It gets a volume of its own, which begins at [`FIRST_DIRECT`].
pub fn is_direct(id: &str) -> bool {
    id.starts_with(USB) || id.starts_with(ASIO)
}

/// Where the volume of such an output begins: 42 dB below the top.
pub const FIRST_DIRECT: f32 = 0.2;

#[derive(Clone, PartialEq, Debug)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

/// On Android the player itself changes the rate, when one is chosen, also without exclusive mode.
const OWN_RATE: bool = cfg!(target_os = "android");

/// What is really happening between the file and the DAC, for the quality panel.
#[derive(Clone, PartialEq, Debug)]
pub struct SignalPath {
    pub device: String,
    pub source: PcmFormat,
    pub exclusive: bool,
    /// Bits and rate handed to the device (exclusive) or to the Windows mixer (shared).
    pub out_bits: u32,
    pub out_rate: u32,
    /// Fewer than those of the file when the device does not take them all.
    pub out_channels: u16,
    /// Why exclusive mode was asked for and not used, or the chosen output on Android.
    pub fallback: Option<String>,
}

impl SignalPath {
    pub fn asio(&self) -> bool {
        #[cfg(windows)]
        return self.device.starts_with(asio::NAMED);
        #[cfg(not(windows))]
        false
    }

    /// True only if every source bit reaches the device unchanged.
    /// `untouched` says that neither the volume nor the equalizer changes the samples.
    pub fn bit_perfect(&self, untouched: bool) -> bool {
        self.exclusive
            && untouched
            && self.source.dsd != Some(Way::Pcm)
            && !self.folded()
            && self.out_rate == self.source.rate
            && self.source.bits.is_some_and(|b| b <= self.out_bits)
    }

    /// True when channels were mixed together for a device that has fewer of them.
    pub fn folded(&self) -> bool {
        self.out_channels < self.source.channels
    }

    /// True when the player changes the rate for a device that does not take the file's own.
    pub fn resampled(&self) -> bool {
        (self.exclusive || OWN_RATE) && self.out_rate != self.source.rate
    }
}

/// What a stage of the signal path does to the sound, shown as the colour of its dot.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    /// Every bit passes as it came.
    Untouched,
    /// Changed without loss, such as a wider container.
    Clean,
    /// The sound is changed, or was already lost in the file.
    Changed,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Stage {
    pub name: &'static str,
    pub text: String,
    pub tone: Tone,
}

/// What the player applies before the device, next to the [`SignalPath`] it opened.
pub struct Chain {
    /// The file, as [`crate::library::Track::quality`] says it.
    pub source: String,
    pub lossy: bool,
    pub replay_gain: Option<f64>,
    pub equalized: bool,
    /// Only what acts: off, or on a mono file, it is `Off`.
    pub crossfeed: Crossfeed,
    /// The gain of the volume, 1.0 at 100%.
    pub gain: f64,
    /// The speaker being cast to, which then plays the file itself.
    pub cast: Option<String>,
    /// The codec of Bluetooth headphones, when it is known.
    pub wireless: Option<String>,
    /// What else changes the sound, each with its name and what it does.
    pub extras: Vec<(&'static str, String)>,
    /// How the rate is changed and the bits are left out, when that is needed.
    pub shaping: Shaping,
}

impl Chain {
    fn changes(&self) -> bool {
        self.gain != 1.0
            || self.equalized
            || self.crossfeed.is_on()
            || self.replay_gain.is_some()
            || !self.extras.is_empty()
    }
}

/// The stages the sound goes through, from the file to the device, only those that act.
pub fn stages(path: Option<&SignalPath>, chain: &Chain) -> Vec<Stage> {
    let stage = |name, text: String, tone| Stage { name, text, tone };
    let source = if chain.lossy {
        Tone::Changed
    } else {
        Tone::Untouched
    };
    let mut all = vec![stage("Fonte", chain.source.clone(), source)];
    if let Some(speaker) = &chain.cast {
        all.push(stage(
            "Rede",
            format!("Pela rede para {speaker}"),
            Tone::Clean,
        ));
        return all;
    }
    let Some(path) = path else {
        return all;
    };
    all.extend(path.source.dsd.map(|way| match way {
        Way::Pcm => {
            let text = format!("Convertido para PCM em {} kHz", khz(path.source.rate));
            stage("DSD", text, Tone::Changed)
        }
        Way::Dop => stage("DSD", "Levado sem mudança, em DoP".into(), Tone::Untouched),
        Way::Native => stage("DSD", "Nativo, sem mudança".into(), Tone::Untouched),
    }));
    if path.folded() {
        let text = format!(
            "{} canais misturados em {}",
            path.source.channels, path.out_channels
        );
        all.push(stage("Canais", text, Tone::Changed));
    }
    if path.resampled() {
        let cut = chain.shaping.cut.name().to_lowercase();
        let (from, to) = (khz(path.source.rate), khz(path.out_rate));
        let text = format!("{from} → {to} kHz, {cut}");
        all.push(stage("Reamostragem", text, Tone::Changed));
    }
    for (name, text) in &chain.extras {
        all.push(stage(name, text.clone(), Tone::Changed));
    }
    if chain.equalized {
        let text = "Ligado, muda o som do arquivo".to_string();
        all.push(stage("Equalizador / Balanço", text, Tone::Changed));
    }
    if chain.crossfeed.is_on() {
        let text = "Um lado passa um pouco para o outro, como em caixas de som".to_string();
        all.push(stage(chain.crossfeed.stage(), text, Tone::Changed));
    }
    // Applied with the volume, in one step with the conversion, after the equalizer.
    if let Some(db) = chain.replay_gain {
        let text = crate::loudness::describe(db);
        all.push(stage("Volume igual", text, Tone::Changed));
    }
    if chain.gain != 1.0 {
        all.push(stage("Volume", volume_text(chain.gain), Tone::Changed));
    }
    all.extend(bits_stage(path, chain));
    let device = if path.asio() {
        let text = "Pelo driver do DAC, sem nada do Windows no caminho";
        stage("ASIO", text.to_string(), Tone::Untouched)
    } else if path.exclusive {
        stage(DIRECT.0, DIRECT.1.to_string(), Tone::Untouched)
    } else {
        let text = format!("{} kHz / 32 bits, {MIXER_NOTE}", khz(path.out_rate));
        stage(MIXER, text, Tone::Changed)
    };
    all.push(device);
    let perfect = path.bit_perfect(!chain.changes());
    let output = match dsd::raw_rate(path.source) {
        Some(rate) => format!("{}: {}", path.device, dsd::name(rate)),
        None => format!(
            "{}: {} bits / {} kHz",
            path.device,
            path.out_bits,
            khz(path.out_rate)
        ),
    };
    let tone = if perfect {
        Tone::Untouched
    } else {
        Tone::Clean
    };
    all.push(stage("Saída", output, tone));
    if let Some(codec) = &chain.wireless {
        // All of them leave something out, the best ones very little.
        all.push(stage("Bluetooth", codec.clone(), Tone::Changed));
    }
    all
}

/// Rounding to fewer bits with dither, or a wider container. Mirrors [`Converter::push`]; the
/// shared mode gets floats, so nothing is rounded there.
fn bits_stage(path: &SignalPath, chain: &Chain) -> Option<Stage> {
    if !path.exclusive || path.source.is_raw() {
        return None;
    }
    let bits = path.source.bits.unwrap_or(24);
    let name = "Conversão de bits";
    let changed = chain.changes() || path.resampled() || path.folded();
    if path.out_bits < 32 && (changed || bits > path.out_bits) {
        let text = match chain.shaping.dither.on(path.out_bits) {
            Dither::None => format!("Arredondado para {} bits, sem dither", path.out_bits),
            Dither::Shaped => format!("Noise shaping para {} bits", path.out_bits),
            dither => format!("Dither {} para {} bits", dither.name(), path.out_bits),
        };
        return Some(Stage {
            name,
            text,
            tone: Tone::Changed,
        });
    }
    let from = path.source.bits.filter(|&b| b < path.out_bits)?;
    let text = format!("{from} → {} bits, sem perda", path.out_bits);
    Some(Stage {
        name,
        text,
        tone: Tone::Clean,
    })
}

fn volume_text(gain: f64) -> String {
    let percent = (gain.cbrt() * 100.0).round();
    if gain <= 0.0 {
        return "0%, sem som".into();
    }
    format!("{percent:.0}%, {:+.1} dB", 20.0 * gain.log10()).replace('.', ",")
}

/// One line under the stages.
pub fn summary(path: Option<&SignalPath>, chain: &Chain, stages: &[Stage]) -> String {
    if chain.cast.is_some() {
        return "A caixa toca do jeito dela".into();
    }
    if path.is_some_and(|p| p.bit_perfect(!chain.changes())) {
        return "Bit-perfect".into();
    }
    let changed = stages[1..]
        .iter()
        .filter(|s| s.tone == Tone::Changed)
        .count();
    match changed {
        0 => "O caminho não altera o som".into(),
        1 => "O som é alterado em 1 etapa".into(),
        n => format!("O som é alterado em {n} etapas"),
    }
}

#[cfg(windows)]
pub fn list_devices() -> Vec<DeviceInfo> {
    // COM must be initialised on the calling thread, so this uses one of its own.
    std::thread::spawn(|| {
        let _ = wasapi::initialize_mta();
        let mut found = Vec::new();
        let Ok(all) = DeviceEnumerator::new()
            .and_then(|e| e.get_device_collection(Direction::Render).map(|c| (e, c)))
        else {
            return found;
        };
        for i in 0..all.1.get_nbr_devices().unwrap_or(0) {
            if let Ok(d) = all.1.get_device_at_index(i)
                && let (Ok(id), Ok(name)) = (d.get_id(), d.get_friendlyname())
            {
                found.push(DeviceInfo { id, name });
            }
        }
        found.extend(asio::drivers());
        found
    })
    .join()
    .unwrap_or_default()
}

/// The output that Windows sends the sound to when none is chosen.
#[cfg(windows)]
pub fn default_device() -> Option<String> {
    let ask = || {
        let _ = wasapi::initialize_mta();
        Windows::default().default_id()
    };
    std::thread::spawn(ask).join().ok()?
}

const LOST: &str = "O dispositivo de som foi desconectado. A música foi pausada.";
const NO_DEVICE: &str = "Nenhum dispositivo de som foi encontrado.";

/// The sound devices of the PC, behind a trait so that the engine can be tested without them.
trait Devices {
    fn default_id(&self) -> Option<String>;
    fn is_active(&self, id: &str) -> bool;
    /// True when shared mode too plays at the first of the rates asked for that it can, so that
    /// other files are resampled for it here. Windows leaves that to its mixer.
    fn shared_takes_rates(&self) -> bool {
        false
    }
    /// `wide` asks exclusive mode for a container wider than a 16-bit source. Exclusive mode
    /// takes the first of `rates` that the device accepts; see [`rates`].
    fn open(
        &self,
        id: &str,
        format: PcmFormat,
        exclusive: bool,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath)>;
    /// Whether a subwoofer is wanted from the next device that is opened.
    fn want_sub(&self, _: bool) {}
    /// Called with the device about to be opened, which may have a volume of its own.
    fn ready(&self, _: &str) {}
    /// Nothing plays any more: what was kept for the next stream is let go.
    fn rest(&self) {}
}

/// A stream opened on a device.
trait Port {
    /// Waits until the device wants more. False when `ms` passed without that.
    fn wait(&self, ms: u32) -> bool;
    /// Frames that can be written now.
    fn space(&self) -> Result<usize>;
    fn write(&self, bytes: &[u8]) -> Result<()>;
    /// True when it fills what is missing by itself, once that can wait no longer. Otherwise
    /// exclusive mode needs the whole buffer on every event, even when starved.
    fn patient(&self) -> bool {
        false
    }
    /// Frames handed to the device and not heard yet.
    fn pending(&self) -> u64;
    fn start(&self) -> Result<()>;
    /// Lets the last samples written be heard.
    fn drain(&self);
    /// Stops at once and throws away what was written.
    fn stop(&self);
}

/// Says when a stream of the Android mixer wants more. That mixer begins a stream, and takes it
/// up again after it ran dry, only once its buffer is full. Waiting for room in a buffer that is
/// half full would then last for ever, so while nothing moves any room is filled.
#[cfg(any(test, target_os = "android"))]
#[derive(Default)]
struct Pace {
    /// Frames the mixer had taken when last seen, and when that last grew, since the start.
    taken: i64,
    moved: Option<Instant>,
}

#[cfg(any(test, target_os = "android"))]
impl Pace {
    /// Longer than the mixer takes between two reads.
    const STILL: Duration = Duration::from_millis(100);

    fn started(&mut self, taken: i64) {
        *self = Pace { taken, moved: None };
    }

    fn see(&mut self, taken: i64, now: Instant) {
        if taken != self.taken {
            self.taken = taken;
            self.moved = Some(now);
        }
    }

    fn still(&self, now: Instant) -> bool {
        self.moved
            .is_none_or(|t| now.saturating_duration_since(t) >= Pace::STILL)
    }

    fn wants(&self, free: usize, size: usize, now: Instant) -> bool {
        free >= (size / 2).max(1) || (free > 0 && self.still(now))
    }
}

/// The device to play on: the chosen one while it is active, otherwise the Windows default.
fn wanted(devices: &dyn Devices, chosen: Option<&str>) -> Option<String> {
    match chosen {
        Some(id) if devices.is_active(id) => Some(id.to_string()),
        _ => devices.default_id(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Change {
    Stay,
    Move,
    /// The device in use went away: the music stops rather than jump to the speakers.
    Lost,
}

fn change(used: &str, still_active: bool, wanted: Option<&str>) -> Change {
    if !still_active {
        Change::Lost
    } else if wanted.is_none_or(|w| w == used) {
        Change::Stay
    } else {
        Change::Move
    }
}

/// Tells the output thread, and through [`Shared::devices`] the interface, about device changes.
#[cfg(windows)]
fn watch(shared: &Arc<Shared>) -> Option<DeviceEventRegistration> {
    let tell = |shared: Arc<Shared>| {
        move || {
            shared.devices.fetch_add(1, AcqRel);
            shared.wake();
        }
    };
    let mut callbacks = DeviceEventCallbacks::new();
    let changed = tell(shared.clone());
    callbacks.set_device_state_callback(move |_, _| changed());
    let changed = tell(shared.clone());
    callbacks.set_device_added_callback(move |_| changed());
    let changed = tell(shared.clone());
    callbacks.set_device_removed_callback(move |_| changed());
    let changed = tell(shared.clone());
    callbacks.set_default_device_callback(move |_, _, _| changed());
    let devices = DeviceEnumerator::new().ok()?;
    devices.register_notification_callback(callbacks).ok()
}

/// Asks Windows to treat this thread as audio, so that a busy PC does not interrupt the sound.
#[cfg(windows)]
fn go_first() -> bool {
    use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
    let task: Vec<u16> = "Pro Audio".encode_utf16().chain([0]).collect();
    let mut index = 0;
    // SAFETY: the name ends in zero and outlives the call. Windows ends it with the thread.
    let handle = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
    !handle.is_null()
}

/// How samples are laid out for the device.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    Float32,
    Int { store: u32, valid: u32 },
}

impl Layout {
    fn bytes(self) -> usize {
        match self {
            Layout::Float32 => 4,
            Layout::Int { store, .. } => store as usize / 8,
        }
    }
}

/// The gain, moved over 10 ms whenever it changes, so that nothing clicks. It starts silent.
#[derive(Default)]
struct Level {
    now: f64,
    target: f64,
    step: f64,
    /// Frames until `now` reaches `target`.
    left: usize,
}

impl Level {
    fn aim(&mut self, target: f64, rate: u32) {
        if target != self.target {
            self.left = (rate as usize / 100).max(1);
            self.step = (target - self.now) / self.left as f64;
            self.target = target;
        }
    }

    fn next(&mut self) -> f64 {
        if self.left > 0 {
            self.left -= 1;
            self.now = if self.left == 0 {
                self.target
            } else {
                self.now + self.step
            };
        }
        self.now
    }
}

/// Applies volume and converts to the device layout. Untouched at full volume.
struct Converter {
    layout: Layout,
    source_bits: u32,
    /// The samples come from the equalizer, so they use all 32 bits.
    equalized: bool,
    rng: u32,
    dither: Dither,
    /// For [`Dither::High`] the last noise of each channel, for [`Dither::Shaped`] its last errors,
    /// the newest first.
    errors: Vec<[f64; SHAPE.len()]>,
    /// The channels of what comes in now.
    channels: usize,
    /// The volume of the sound before the one of the listener.
    makeup: f64,
    /// For mono and stereo: the delay of each speaker and the subwoofer.
    aligner: Aligner,
    /// Each sample goes out this many times: twice for a mono file on a stereo-only device.
    copies: usize,
    /// For a file with more channels than the device has.
    fold: Option<Fold>,
    /// Measures each sample as it goes out.
    probe: Probe,
}

/// Where [`Dither::Shaped`] puts the error: low around 4 kHz at 44.1 and 48 kHz, where the ear hears
/// best, after Lipshitz, Vanderkooy and Wannamaker.
const SHAPE: [f64; 5] = [2.033, -2.165, 1.959, -1.590, 0.6149];

/// Mixes many channels into two, as loud as fits: never louder than the file, and never cut.
struct Fold {
    /// What each channel gives to the left and to the right.
    parts: Vec<[f64; 2]>,
    out: Vec<i32>,
}

impl Fold {
    /// The channels in the order of WAV and FLAC files. The one for the subwoofer is left out, as
    /// is usual: small speakers and headphones only suffer from it.
    fn new(channels: u16) -> Fold {
        const LOW: f64 = std::f64::consts::FRAC_1_SQRT_2;
        let (left, right, both) = ([1.0, 0.0], [0.0, 1.0], [LOW, LOW]);
        let (back_left, back_right) = ([LOW, 0.0], [0.0, LOW]);
        let none = [0.0, 0.0];
        let mut parts = match channels {
            3 => vec![left, right, both],
            4 => vec![left, right, back_left, back_right],
            5 => vec![left, right, both, back_left, back_right],
            6 => vec![left, right, both, none, back_left, back_right],
            7 => vec![left, right, both, none, [0.5, 0.5], back_left, back_right],
            _ => {
                let (bl, br) = (back_left, back_right);
                let mut all = vec![left, right, both, none, bl, br, bl, br];
                all.resize(channels.into(), none);
                all
            }
        };
        let most = (0..2)
            .map(|side| parts.iter().map(|p| p[side]).sum::<f64>())
            .fold(1.0, f64::max);
        parts.iter_mut().flatten().for_each(|p| *p /= most);
        Fold {
            parts,
            out: Vec::new(),
        }
    }

    fn run(&mut self, samples: &[i32]) {
        self.out.clear();
        for frame in samples.chunks_exact(self.parts.len()) {
            let mut sums = [0.0; 2];
            for (&s, part) in frame.iter().zip(&self.parts) {
                sums[0] += f64::from(s) * part[0];
                sums[1] += f64::from(s) * part[1];
            }
            self.out.extend(sums.map(|s| s.round() as i32));
        }
    }
}

impl Converter {
    /// For samples as `format` says, on a device with `channels` channels that plays at `rate`.
    #[cfg(any(windows, target_os = "android"))]
    fn new(layout: Layout, format: PcmFormat, rate: u32, channels: u16) -> Converter {
        let fold = (channels < format.channels).then(|| Fold::new(format.channels));
        let heard = format.channels.min(channels);
        Converter {
            layout,
            source_bits: format.bits.unwrap_or(24),
            equalized: false,
            rng: 0x9E37_79B9,
            dither: Dither::default(),
            errors: Vec::new(),
            channels: heard.into(),
            makeup: 1.0,
            aligner: Aligner::new(rate, channels, None),
            copies: usize::from(channels / heard.max(1)),
            fold,
            probe: Probe::new(rate, heard),
        }
    }

    /// DSD goes out as it came. It is no wave that the meters could show.
    fn raw(&self, samples: &[i32], way: Way, out: &mut Vec<u8>) {
        let skip = 4 - self.layout.bytes();
        for s in samples {
            if way == Way::Native {
                // The first bit in time is in the first byte.
                out.extend_from_slice(&s.to_be_bytes());
            } else {
                out.extend_from_slice(&s.to_le_bytes()[skip..]);
            }
        }
    }

    fn noise(&mut self) -> i64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        self.rng as i64
    }

    /// The bytes of a frame for the device.
    fn frame_bytes(&self, channels: usize) -> usize {
        let all = (self.aligner.layout()).map_or(channels * self.copies, |l| l.channels);
        self.layout.bytes() * all
    }

    /// The next samples have `channels` channels, of which the first `heard` are measured.
    fn hear(&mut self, channels: usize, heard: usize) {
        if self.channels != channels {
            self.channels = channels;
            self.errors.clear();
        }
        self.probe.hear(channels, heard);
    }

    fn tune(&mut self, shaping: &Shaping) {
        self.dither = shaping.dither;
        self.aligner.set(shaping.speakers);
    }

    /// What is added to a sample of the channel `c` before it is rounded to steps of `step`.
    fn dithered(&mut self, dither: Dither, c: usize, step: i64) -> f64 {
        let noise = |n: i64| (n & (step - 1)) as f64;
        match dither {
            Dither::None => 0.0,
            // Triangular noise, two steps of the target depth wide.
            Dither::Tpdf => noise(self.noise()) - noise(self.noise()),
            Dither::High => {
                let new = noise(self.noise());
                new - std::mem::replace(&mut self.errors[c][0], new)
            }
            Dither::Shaped => {
                let past: f64 = self.errors[c].iter().zip(SHAPE).map(|(e, k)| e * k).sum();
                noise(self.noise()) - noise(self.noise()) - past
            }
        }
    }

    fn push(&mut self, samples: &[i32], gain: f64, out: &mut Vec<u8>) {
        let gain = gain * self.makeup;
        // Clipped: cut by the equalizer, or changed and at the top. An untouched file is not.
        let equalized = self.equalized;
        let changed = gain != 1.0 || equalized;
        let cut = |s: i32| equalized && (s == i32::MAX || s == i32::MIN);
        match self.layout {
            Layout::Float32 => {
                for &s in samples {
                    let v = (s as f64 / 2_147_483_648.0 * gain) as f32;
                    self.probe.add(v, cut(s) || (changed && v.abs() >= 1.0));
                    for _ in 0..self.copies {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            Layout::Int { store, valid } => {
                let drop = 32 - valid;
                // Dither only where bits are really lost: never on the bit-perfect path.
                let dither =
                    drop > 0 && (gain != 1.0 || self.equalized || self.source_bits > valid);
                let skip = 4 - store as usize / 8;
                let top = i32::MAX as i64 & !((1i64 << drop) - 1);
                let kind = self.dither.on(valid);
                if dither && self.errors.len() < self.channels {
                    self.errors.resize(self.channels, Default::default());
                }
                for (i, &s) in samples.iter().enumerate() {
                    let mut v = s as i64;
                    if gain != 1.0 {
                        // Too loud is cut at the top, never wrapped around.
                        v = ((s as f64 * gain).round() as i64).clamp(i32::MIN.into(), top);
                    }
                    if dither {
                        let step = 1i64 << drop;
                        let c = i % self.channels;
                        let noise = self.dithered(kind, c, step).round() as i64;
                        let round = (v + noise + step / 2) & !(step - 1);
                        if kind == Dither::Shaped {
                            // Without the noise of this sample, as if it were part of the sound.
                            let past: f64 =
                                (self.errors[c].iter().zip(SHAPE)).map(|(e, k)| e * k).sum();
                            let error = round as f64 - (v as f64 - past);
                            let most = 8.0 * step as f64;
                            self.errors[c].rotate_right(1);
                            self.errors[c][0] = error.clamp(-most, most);
                        }
                        v = round.clamp(i32::MIN as i64, (i32::MAX as i64) & !(step - 1));
                    }
                    let full = v >= top || v == i32::MIN as i64;
                    self.probe
                        .add(v as f32 / 2_147_483_648.0, cut(s) || (changed && full));
                    for _ in 0..self.copies {
                        out.extend_from_slice(&(v as i32).to_le_bytes()[skip..]);
                    }
                }
            }
        }
    }

    /// Frame by frame while the level moves, then all at once.
    fn write(&mut self, samples: &[i32], channels: usize, level: &mut Level, out: &mut Vec<u8>) {
        let moving = (level.left * channels).min(samples.len());
        let (moving, steady) = samples.split_at(moving);
        for frame in moving.chunks(channels) {
            let gain = level.next();
            self.push(frame, gain, out);
        }
        if !steady.is_empty() {
            self.push(steady, level.now, out);
        }
    }
}

/// Through the equalizer and the crossfeed, then the converter, into bytes for the device. The
/// resampler comes before, so that both run at the one rate of the device and go on without a
/// break between tracks at other rates; the volume and the ReplayGain come last, together with
/// the dither, so the sound is rounded only once; and the meter sees what the device gets.
fn render(
    equalizer: &mut Processor,
    converter: &mut Converter,
    resampled: bool,
    part: &[i32],
    channels: usize,
    level: &mut Level,
    out: &mut Vec<u8>,
) {
    let idle = equalizer.is_idle();
    let mut fold = converter.fold.take();
    // Changed samples use all 32 bits: dither on the way to fewer.
    converter.equalized = resampled || !idle || fold.is_some();
    let (part, channels) = match &mut fold {
        Some(fold) => {
            fold.run(part);
            (&fold.out[..], 2)
        }
        None => (part, channels),
    };
    let part = if idle {
        converter.makeup = 1.0;
        part
    } else {
        equalizer.process(part);
        converter.makeup = equalizer.makeup();
        equalizer.last()
    };
    if channels > 2 || converter.aligner.is_idle() {
        converter.hear(channels, channels);
        converter.write(part, channels, level, out);
    } else {
        converter.equalized = true;
        let mut aligner = std::mem::take(&mut converter.aligner);
        let wide = aligner.channels();
        let part = aligner.run(part, channels);
        let (channels, copies) = (wide, std::mem::replace(&mut converter.copies, 1));
        converter.hear(channels, 2);
        converter.write(part, channels, level, out);
        converter.copies = copies;
        converter.aligner = aligner;
    }
    converter.fold = fold;
}

struct Stream {
    port: Box<dyn Port>,
    /// What the chunks bring. The device plays at `rate`, through `resampler` when it differs.
    format: PcmFormat,
    rate: u32,
    resampler: Option<Resampler>,
    converter: Converter,
    exclusive: bool,
    /// Exclusive mode was asked for and not available. It is tried again with another track.
    fallback: bool,
    /// Opened for samples that get changed. See [`widens`].
    wide: bool,
    started: bool,
}

impl Stream {
    fn frame_bytes(&self) -> usize {
        self.converter.frame_bytes(self.channels())
    }

    /// The device has an output for a subwoofer, and it is wanted.
    #[cfg(windows)]
    fn place(&mut self, layout: Option<speakers::Layout>) {
        if layout.is_some() {
            self.converter.copies = 1;
            self.converter.aligner = Aligner::new(self.rate, 2, layout);
        }
    }

    /// The channels that the sound has after the ones too many were mixed in.
    fn channels(&self) -> usize {
        match &self.converter.fold {
            Some(_) => 2,
            None => self.format.channels.into(),
        }
    }

    /// `frames` frames of silence for the device, which for DSD is a pattern and not zeros.
    fn silence(&self, frames: usize, out: &mut Vec<u8>) {
        let way = self.format.dsd.filter(|_| self.format.is_raw());
        let Some(way) = way else {
            return out.resize(out.len() + frames * self.frame_bytes(), 0);
        };
        let mut samples = Vec::new();
        dsd::silence(way, frames, self.channels(), &mut false, &mut samples);
        self.converter.raw(&samples, way, out);
    }

    fn start(&mut self) -> Result<()> {
        if !self.started {
            self.port.start()?;
            self.started = true;
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.port.stop();
        self.started = false;
    }
}

/// True when something on the way changes the samples. Any new processing joins here.
fn changes_signal(gain: f64, equalizer: &Equalizer, leveled: bool, resampled: bool) -> bool {
    gain != 1.0 || equalizer.changes_sound() || leveled || resampled
}

/// Rates exclusive mode offers, as the listener chose them.
pub const RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// The highest rates upsampling may go to, as the listener chooses them.
pub const UPS: [u32; 4] = [96_000, 192_000, 384_000, 768_000];

/// The rate the sound should go out at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Aim {
    /// The one of each file.
    #[default]
    Own,
    /// Always the same.
    Fixed(u32),
    /// The one of each file doubled as often as it stays within this and the device takes it.
    Up(u32),
}

impl From<Option<u32>> for Aim {
    fn from(rate: Option<u32>) -> Aim {
        rate.map_or(Aim::Own, Aim::Fixed)
    }
}

/// Rates to ask exclusive mode for, best first: the chosen one, or the file's own. Then one of
/// the same family, which resamples by a simple ratio, then the highest.
/// A file in DSD plays at its own rate or not at all.
fn rates(format: PcmFormat, aim: Aim) -> Vec<u32> {
    if format.is_raw() {
        return vec![format.rate];
    }
    let source = format.rate;
    let mut all = Vec::new();
    if let Aim::Up(most) = aim {
        let doubled = |n| source.checked_mul(1u32 << n).filter(|&r| r <= most);
        all.extend((1..8).rev().filter_map(doubled));
    }
    let first = match aim {
        Aim::Fixed(rate) => rate,
        Aim::Own | Aim::Up(_) => source,
    };
    let family: &[u32] = if first.is_multiple_of(11_025) {
        &[88_200, 176_400, 44_100]
    } else if first.is_multiple_of(8_000) {
        &[96_000, 192_000, 48_000]
    } else {
        &[]
    };
    all.push(first);
    for &rate in family.iter().chain(RATES.iter().rev()).chain([&source]) {
        if !all.contains(&rate) {
            all.push(rate);
        }
    }
    all.retain(|&rate| rate == source || resample::supports(source, rate));
    all
}

/// A 16-bit file whose samples get changed goes out wider, so that the changes are not rounded
/// back to 16 bits and quiet passages keep their detail.
fn widens(format: PcmFormat, changed: bool) -> bool {
    changed && format.bits.is_some_and(|b| b <= 16)
}

/// Exclusive layouts to ask for, best first: the smallest that holds the source, the last ones
/// for picky devices. A mono file is also offered as stereo, for devices without mono, and so is
/// one with more than two channels.
#[cfg(any(windows, target_os = "android"))]
fn candidates(format: PcmFormat, wide: bool) -> Vec<(u32, u32, u16)> {
    let layouts = |wide: bool| -> &[(u32, u32)] {
        match (format.dsd, format.bits) {
            (Some(Way::Dop), _) => return &[(24, 24), (32, 24), (32, 32)],
            (Some(Way::Native), _) => return &[(32, 32)],
            _ => {}
        }
        match format.bits {
            Some(b) if b <= 16 && wide => &[(32, 24), (32, 32), (24, 24), (16, 16)],
            Some(b) if b <= 16 => &[(16, 16), (24, 24), (32, 24), (32, 32)],
            Some(b) if b > 24 => &[(32, 32), (24, 24), (32, 24), (16, 16)],
            _ => &[(24, 24), (32, 24), (32, 32), (16, 16)],
        }
    };
    let mut channels = vec![format.channels];
    if format.channels != 2 && !format.is_raw() {
        channels.push(2);
    }
    let each = |c: u16| {
        let layouts = layouts(wide || c < format.channels);
        layouts.iter().map(move |&(store, valid)| (store, valid, c))
    };
    channels.into_iter().flat_map(each).collect()
}

/// The sound devices of Windows.
#[cfg(windows)]
#[derive(Default)]
struct Windows {
    sub: std::cell::Cell<bool>,
}

#[cfg(windows)]
impl Windows {
    fn device(&self, id: &str) -> Option<Device> {
        DeviceEnumerator::new().ok()?.get_device(id).ok()
    }
}

#[cfg(windows)]
impl Devices for Windows {
    fn default_id(&self) -> Option<String> {
        let devices = DeviceEnumerator::new().ok()?;
        devices
            .get_default_device(Direction::Render)
            .ok()?
            .get_id()
            .ok()
    }

    /// A device that was unplugged is still known to Windows, only not active.
    fn is_active(&self, id: &str) -> bool {
        if id.starts_with(ASIO) {
            return asio::installed(id);
        }
        self.device(id).and_then(|d| d.get_state().ok()) == Some(DeviceState::Active)
    }

    fn open(
        &self,
        id: &str,
        format: PcmFormat,
        exclusive: bool,
        wide: bool,
        rates: &[u32],
    ) -> Result<(Stream, SignalPath)> {
        if id.starts_with(ASIO) {
            return asio::open(id, format, rates);
        }
        let device = self.device(id).ok_or_else(|| anyhow!("{LOST}"))?;
        open_on(&device, format, exclusive, wide, rates, self.sub.get())
    }

    fn want_sub(&self, sub: bool) {
        self.sub.set(sub);
    }
}

#[cfg(windows)]
fn open_on(
    device: &Device,
    format: PcmFormat,
    exclusive: bool,
    wide: bool,
    rates: &[u32],
    sub: bool,
) -> Result<(Stream, SignalPath)> {
    let name = device.get_friendlyname().unwrap_or_default();
    // Files with more channels have their own for the subwoofer.
    let sub = sub && format.channels <= 2 && !format.is_raw();
    let mut fallback = None;
    if exclusive {
        match open_exclusive(device, format, wide, rates, sub) {
            Ok((stream, bits)) => {
                let converter = &stream.converter;
                let channels = converter.frame_bytes(stream.channels()) / converter.layout.bytes();
                let path = SignalPath {
                    device: name,
                    source: format,
                    exclusive: true,
                    out_bits: bits,
                    out_rate: stream.rate,
                    out_channels: channels as u16,
                    fallback: None,
                };
                return Ok((stream, path));
            }
            Err(e) if format.is_raw() => return Err(e),
            Err(e) => fallback = Some(e.to_string()),
        }
    }
    if format.is_raw() {
        // The mixer would make noise of it.
        return Err(anyhow!("o mixer do Windows não leva DSD"));
    }
    let mixer = (device.get_iaudioclient().and_then(|c| c.get_mixformat())).ok();
    let mixer_rate = mixer
        .as_ref()
        .map_or(format.rate, |m| m.get_samplespersec());
    // Windows leaves the bass out when the device has no output for it.
    let place = (mixer.filter(|_| sub))
        .and_then(|m| speakers::Layout::of(m.get_nchannels(), m.get_dwchannelmask()).zip(Some(m)));
    let (mut stream, channels) = match &place {
        Some((layout, mix)) => {
            let stream = open_shared(device, format, Some((*layout, mix.get_dwchannelmask())))?;
            (stream, layout.channels as u16)
        }
        None => (open_shared(device, format, None)?, format.channels),
    };
    stream.fallback = fallback.is_some();
    let path = SignalPath {
        device: name,
        source: format,
        exclusive: false,
        out_bits: 32,
        out_rate: mixer_rate,
        out_channels: channels,
        fallback,
    };
    Ok((stream, path))
}

/// The first of `rates`, with its best layout, that `accepts` takes. Resampled samples use all
/// the bits, so they get the wide layouts.
#[cfg(any(windows, target_os = "android"))]
fn choose<T>(
    format: PcmFormat,
    wide: bool,
    rates: &[u32],
    mut accepts: impl FnMut(u32, u32, u16, u32) -> Option<T>,
) -> Option<(u32, u32, u16, u32, T)> {
    rates.iter().find_map(|&rate| {
        let wide = widens(format, wide || rate != format.rate);
        candidates(format, wide)
            .into_iter()
            .find_map(|(store, valid, channels)| {
                let ok = accepts(store, valid, channels, rate)?;
                Some((store, valid, channels, rate, ok))
            })
    })
}

#[cfg(windows)]
fn open_exclusive(
    device: &Device,
    format: PcmFormat,
    wide: bool,
    rates: &[u32],
    sub: bool,
) -> Result<(Stream, u32)> {
    let mut client = device.get_iaudioclient()?;
    let ask = |store: u32, valid: u32, channels: u16, rate: u32, mask: Option<u32>| {
        let want = WaveFormat::new(
            store as usize,
            valid as usize,
            SampleType::Int,
            rate as usize,
            channels as usize,
            mask,
        );
        client.is_supported_exclusive_with_quirks(&want).ok()
    };
    let with_sub = SUB_LAYOUTS
        .into_iter()
        .filter(|_| sub)
        .find_map(|(channels, mask)| {
            let wanted = PcmFormat { channels, ..format };
            let layout = speakers::Layout::of(channels, mask)?;
            // Only with all of these channels: fewer have no place for the subwoofer.
            let found = choose(wanted, true, rates, |store, valid, c, rate| {
                ask(store, valid, c, rate, Some(mask)).filter(|_| c == channels)
            })?;
            Some((found, Some(layout)))
        });
    let plain = || {
        let found = choose(format, wide, rates, |store, valid, channels, rate| {
            ask(store, valid, channels, rate, None)
        })?;
        Some((found, None))
    };
    let ((store, valid, channels, rate, wave), place) =
        with_sub.or_else(plain).ok_or_else(|| {
            anyhow!(
                "o dispositivo não aceita {} kHz com {} canais",
                khz(format.rate),
                format.channels
            )
        })?;

    let (_, min_period) = client.get_device_period()?;
    // 30 ms leaves room for a busy PC, and is still quick to react.
    let mut period =
        client.calculate_aligned_period_near(min_period.max(300_000), Some(128), &wave)?;
    let mut result = Ok(());
    for _ in 0..2 {
        let mode = StreamMode::EventsExclusive { period_hns: period };
        result = client.initialize_client(&wave, Direction::Render, mode, None);
        match &result {
            Err(WasapiError::Windows(e)) if e.code().0 as u32 == 0x8889_0019 => {
                // Buffer size not aligned: the device says which size it wants.
                let frames = client.get_buffer_size()?;
                period = calculate_period_100ns(frames as i64, rate as i64);
                client = device.get_iaudioclient()?;
            }
            _ => break,
        }
    }
    result.map_err(|e| match &e {
        WasapiError::Windows(w) => match w.code().0 as u32 {
            0x8889_000A => anyhow!("outro programa está usando o dispositivo"),
            0x8889_000E => anyhow!("o modo exclusivo está desativado no Windows"),
            _ => anyhow!("{e}"),
        },
        _ => anyhow!("{e}"),
    })?;
    let layout = Layout::Int { store, valid };
    let mut stream = finish(client, PcmFormat { rate, ..format }, layout, true, channels)?;
    stream.format = format;
    stream.place(place);
    Ok((stream, valid))
}

/// The devices that have an output for a subwoofer, as Windows names their speakers: 5.1, 7.1,
/// 2.1, and interfaces with four outputs.
#[cfg(windows)]
const SUB_LAYOUTS: [(u16, u32); 4] = [(6, 0x3F), (8, 0x63F), (3, 0xB), (4, 0x33)];

#[cfg(windows)]
fn open_shared(
    device: &Device,
    format: PcmFormat,
    sub: Option<(speakers::Layout, u32)>,
) -> Result<Stream> {
    let mut client = device.get_iaudioclient()?;
    let channels = sub.map_or(format.channels, |(layout, _)| layout.channels as u16);
    let wave = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        format.rate as usize,
        channels.into(),
        sub.map(|(_, mask)| mask),
    );
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 1_000_000,
    };
    client.initialize_client(&wave, Direction::Render, mode, None)?;
    let mut stream = finish(client, format, Layout::Float32, false, channels)?;
    stream.place(sub.map(|(layout, _)| layout));
    Ok(stream)
}

#[cfg(windows)]
fn finish(
    client: AudioClient,
    format: PcmFormat,
    layout: Layout,
    exclusive: bool,
    channels: u16,
) -> Result<Stream> {
    let port = Wasapi {
        event: client.set_get_eventhandle()?,
        render: client.get_audiorenderclient()?,
        buffer_frames: client.get_buffer_size()?,
        client,
        exclusive,
        frame_bytes: layout.bytes() * usize::from(channels),
        rate: format.rate,
    };
    Ok(Stream {
        port: Box::new(port),
        format,
        rate: format.rate,
        resampler: None,
        converter: Converter::new(layout, format, format.rate, channels),
        exclusive,
        fallback: false,
        wide: false,
        started: false,
    })
}

#[cfg(windows)]
struct Wasapi {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
    buffer_frames: u32,
    exclusive: bool,
    frame_bytes: usize,
    rate: u32,
}

#[cfg(windows)]
impl Port for Wasapi {
    fn wait(&self, ms: u32) -> bool {
        self.event.wait_for_event(ms).is_ok()
    }

    fn space(&self) -> Result<usize> {
        Ok(self.client.get_available_space_in_frames()? as usize)
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        Ok(self.render.write_to_device(bytes, None)?)
    }

    fn pending(&self) -> u64 {
        if self.exclusive {
            self.buffer_frames as u64
        } else {
            self.client.get_current_padding().unwrap_or(0) as u64
        }
    }

    fn start(&self) -> Result<()> {
        Ok(self.client.start_stream()?)
    }

    fn drain(&self) {
        let silence = |frames: usize| vec![0u8; frames * self.frame_bytes];
        if self.exclusive {
            let silence = silence(self.buffer_frames as usize);
            for _ in 0..2 {
                if !self.wait(200) || self.render.write_to_device(&silence, None).is_err() {
                    break;
                }
            }
            self.wait(200);
        } else {
            // The mixer keeps some sound of its own after the buffer: silence pushes it out.
            let room = self.space().unwrap_or(0).min(self.rate as usize / 50);
            let _ = self.render.write_to_device(&silence(room), None);
            for _ in 0..50 {
                if self.client.get_current_padding().unwrap_or(0) == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn stop(&self) {
        let _ = self.client.stop_stream();
        let _ = self.client.reset_stream();
    }
}

pub fn khz(rate: u32) -> String {
    let k = rate as f64 / 1000.0;
    if rate.is_multiple_of(1000) {
        format!("{k:.0}")
    } else {
        format!("{k}").replace('.', ",")
    }
}

/// Runs for the life of the app on its own thread.
#[cfg(windows)]
pub fn run(control: Control, chunks: Receiver<Chunk>) {
    let _ = wasapi::initialize_mta();
    go_first();
    let _watching = watch(&control.shared);
    let mut engine = Engine::new(control, chunks, Box::new(Windows::default()));
    while !engine.shared.quit.load(Relaxed) {
        engine.turn();
    }
    engine.close();
}

/// Tries to get a lost stream back this many times, waiting twice as long each time.
const RETRIES: u32 = 5;
/// After this long without trouble, the count of tries starts over.
const FORGIVEN: Duration = Duration::from_secs(30);

struct Engine {
    shared: Arc<Shared>,
    control: Control,
    chunks: Receiver<Chunk>,
    current: Option<Chunk>,
    /// Samples of `current` already sent.
    offset: usize,
    stream: Option<Stream>,
    generation: u64,
    config: u64,
    bytes: Vec<u8>,
    equalizer: Processor,
    equalizer_version: u64,
    level: Level,
    devices: Box<dyn Devices>,
    /// The device of this stretch of playing, until a pause or the end of the queue.
    used: Option<String>,
    /// Source rate and the rate exclusive mode opened for it on `used`.
    learned: Vec<(u32, u32)>,
    path: Option<SignalPath>,
    /// What the input last pushed into the resampler is, for the output it gives later.
    pushed: Option<Status>,
    /// Whether two tracks were mixed in it.
    mixed: bool,
    /// The device changes seen, and when to look at them: they come in bursts.
    seen: u64,
    look_at: Option<Instant>,
    shaping: Shaping,
    settle: Duration,
    /// Generation and queue entry last sent to the device.
    fed: (u64, u64),
    failures: u32,
    failed_at: Option<Instant>,
    retry_wait: Duration,
}

impl Engine {
    fn new(control: Control, chunks: Receiver<Chunk>, devices: Box<dyn Devices>) -> Engine {
        Engine {
            shared: control.shared.clone(),
            control,
            chunks,
            current: None,
            offset: 0,
            stream: None,
            generation: 0,
            config: 0,
            bytes: Vec::new(),
            equalizer: Processor::new(),
            equalizer_version: 0,
            level: Level::default(),
            devices,
            used: None,
            learned: Vec::new(),
            path: None,
            pushed: None,
            mixed: false,
            seen: 0,
            look_at: None,
            shaping: Shaping::default(),
            settle: Duration::from_millis(400),
            fed: (u64::MAX, 0),
            failures: 0,
            failed_at: None,
            retry_wait: Duration::from_millis(100),
        }
    }

    /// One step. Whatever goes wrong in it, a panic included, is dealt with here.
    fn turn(&mut self) {
        let sending = self.sending();
        let done = catch_unwind(AssertUnwindSafe(|| self.step()));
        match done {
            Ok(Ok(())) => {}
            Ok(Err(e)) => self.recover(&e),
            Err(_) => self.recover(&anyhow!("a saída de som falhou")),
        }
        // Nothing goes to the device any more: the meters fall to silence.
        if sending && !self.sending() {
            self.shared.readout.rest();
        }
    }

    fn sending(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.started)
    }

    /// The stream failed: sleep and resume, a driver that restarts, a new format in Windows.
    /// The device gets a few more tries while it is still there.
    fn recover(&mut self, error: &anyhow::Error) {
        self.stream = None;
        self.devices.rest();
        crate::log::write(&format!("the sound output failed: {error:#}"));
        if self.failed_at.is_none_or(|t| t.elapsed() > FORGIVEN) {
            self.failures = 0;
        }
        self.failed_at = Some(Instant::now());
        self.failures += 1;
        if self.failures > RETRIES {
            return self.give_up(why(error));
        }
        std::thread::sleep(self.retry_wait * (1 << (self.failures - 1)));
        if let Some(used) = &self.used
            && !self.devices.is_active(used)
        {
            return self.give_up(LOST.into());
        }
        // What was in the lost buffer was not heard: go on from what was.
        self.control.restart(self.generation);
    }

    /// Pauses, so that the sound does not come back by surprise, and says why.
    fn give_up(&mut self, message: String) {
        self.stream = None;
        self.devices.rest();
        self.used = None;
        self.failures = 0;
        self.shared.halt(message);
    }

    /// Makes `current` hold audio of the latest generation, dropping whatever a seek made stale.
    fn refill(&mut self, wait: Duration) -> bool {
        let generation = self.shared.generation.load(Acquire);
        if generation != self.generation {
            self.quiet();
            self.generation = generation;
            self.level = Level::default();
            self.equalizer.forget();
            if let Some(stream) = &mut self.stream {
                stream.converter.aligner.forget();
            }
        }
        loop {
            if let Some(c) = &self.current {
                if c.generation == generation && (c.end || self.offset < c.samples.len()) {
                    return true;
                }
                self.current = None;
            }
            let next = if wait.is_zero() {
                self.chunks
                    .try_recv()
                    .map_err(|e| e == TryRecvError::Disconnected)
            } else {
                self.chunks
                    .recv_timeout(wait)
                    .map_err(|e| e == RecvTimeoutError::Disconnected)
            };
            match next {
                Ok(c) => {
                    self.current = Some(c);
                    self.offset = 0;
                }
                Err(disconnected) => {
                    if disconnected {
                        self.shared.quit.store(true, Relaxed);
                    }
                    return false;
                }
            }
        }
    }

    fn step(&mut self) -> Result<()> {
        let config = self.shared.config_version.load(Acquire);
        if config != self.config {
            self.config = config;
            self.close();
        }

        if self.shared.paused.load(Acquire) {
            // Lets other programs use the device, and the next play choose it again.
            self.close();
            self.refill(Duration::ZERO);
            // Every change wakes this thread; the limit is only a safeguard.
            std::thread::park_timeout(Duration::from_secs(1));
            return Ok(());
        }
        self.follow();
        if self.shared.paused.load(Acquire) {
            // The device went away: nothing else is opened in its place.
            return Ok(());
        }

        // Nothing to play: wait without holding the CPU.
        let running = self.stream.as_ref().is_some_and(|s| s.started);
        let wait = if running {
            Duration::ZERO
        } else {
            Duration::from_millis(30)
        };
        let ready = self.refill(wait);
        if !ready && !running {
            return Ok(());
        }

        if let Some(c) = &self.current {
            if c.end {
                if let Some(mut s) = self.stream.take() {
                    self.let_out(&mut s);
                    s.port.drain();
                    s.stop();
                }
                self.devices.rest();
                self.current = None;
                self.used = None;
                self.shared.finished(self.generation);
                return Ok(());
            }
            let (format, generation, uid) = (c.format, c.generation, c.uid);
            if format.is_raw() && Some(self.shared.dsd_way()) != format.dsd {
                // Something has to change the sound now, such as the volume. Until it is read
                // again as PCM, nothing of it goes out.
                self.quiet();
                self.current = None;
                self.control.restart(self.generation);
                return Ok(());
            }
            // Another track was asked for: exclusive mode may be free by now.
            let asked = generation != self.fed.0 && uid != self.fed.1;
            // Reopening mid-track would cut the sound, and between tracks of an album it would
            // break the gapless join: a new width waits for a track the listener asks for.
            let wide = self.wide(format);
            let stale = |s: &Stream| {
                !self.takes(s, format) || (asked && (s.fallback || (s.exclusive && s.wide != wide)))
            };
            if self.stream.as_ref().is_none_or(stale) {
                if let Some(mut s) = self.stream.take() {
                    self.let_out(&mut s);
                    s.port.drain();
                    s.stop();
                }
                self.open(format)?;
            }
        }
        self.feed()
    }

    /// Stops what plays, without a click, and forgets the device.
    fn close(&mut self) {
        self.quiet();
        self.stream = None;
        self.devices.rest();
        self.used = None;
        self.learned.clear();
    }

    /// The gain of the volume. A DAC driven directly has one of its own, so that the one meant
    /// for the mixer, which may be full, never reaches it.
    fn gain(&self) -> f64 {
        if self.used.as_ref().is_some_and(|id| is_direct(id)) {
            self.shared.direct_gain()
        } else {
            self.shared.gain()
        }
    }

    /// Moves to a new default device, or to the chosen one coming back. Stops if the one in use
    /// went away.
    fn follow(&mut self) {
        let seen = self.shared.devices.load(Acquire);
        if seen != self.seen {
            self.seen = seen;
            self.look_at = Some(Instant::now() + self.settle);
        }
        if self.look_at.is_none_or(|t| Instant::now() < t) {
            return;
        }
        self.look_at = None;
        let Some(used) = self.used.clone() else {
            return;
        };
        let chosen = self.shared.output_config().0;
        let wanted = wanted(&*self.devices, chosen.as_deref());
        match change(&used, self.devices.is_active(&used), wanted.as_deref()) {
            Change::Stay => {}
            Change::Move => {
                self.close();
                self.control.restart(self.generation);
            }
            Change::Lost => self.give_up(LOST.into()),
        }
    }

    fn open(&mut self, format: PcmFormat) -> Result<()> {
        let (chosen, exclusive) = self.shared.output_config();
        let Some(wanted) = wanted(&*self.devices, chosen.as_deref()) else {
            let message = if self.used.is_some() { LOST } else { NO_DEVICE };
            self.give_up(message.into());
            return Ok(());
        };
        if let Some(used) = &self.used
            && change(used, self.devices.is_active(used), Some(&wanted)) == Change::Lost
        {
            self.give_up(LOST.into());
            return Ok(());
        }
        if self.used.as_ref() != Some(&wanted) {
            self.learned.clear();
            self.shared.forget_refused();
        }
        self.used = Some(wanted.clone());
        // Before the first sample goes out.
        self.shared.plays_on(&wanted);
        self.devices.ready(&wanted);
        if format.is_raw() && Some(self.shared.dsd_way()) != format.dsd {
            // The volume of this device is known only now, and DSD cannot be turned down.
            self.current = None;
            self.control.restart(self.generation);
            return Ok(());
        }
        self.shaping = self.shared.shaping();
        self.devices.want_sub(self.shaping.speakers.sub);
        let aim = self.shared.out_rate();
        let rates = rates(format, aim);
        let wide = self.wide(format);
        let opened = (self.devices).open(&wanted, format, exclusive, wide, &rates);
        let (mut stream, path) = match (opened, format.dsd) {
            (Err(e), Some(way)) if format.is_raw() => {
                // The next try is another way, at last as PCM. The reason may also be another
                // one, such as a device in use, which that try then says.
                crate::log::write(&format!("no DSD this way ({way:?}): {e:#}"));
                self.shared.refuse_dsd(way);
                self.control.restart(self.generation);
                return Ok(());
            }
            (opened, _) => opened?,
        };
        if format.dsd == Some(Way::Pcm) && self.shared.dsd_way() != Way::Pcm {
            // The volume of this device is known only now, and lets DSD through as it is.
            self.control.restart(self.generation);
        }
        if format.is_raw() {
            // Nothing between the file and the device.
        } else if path.exclusive || self.devices.shared_takes_rates() {
            self.learned.retain(|l| l.0 != format.rate);
            self.learned.push((format.rate, stream.rate));
            // With a chosen rate even a file at that rate gets one, for the next file's sake.
            if aim != Aim::Own || stream.rate != format.rate {
                let (cut, channels) = (self.shaping.cut, format.channels as usize);
                let resampler = Resampler::with(cut, format.rate, stream.rate, channels);
                stream.resampler = Some(resampler.ok_or_else(|| anyhow!("taxa sem suporte"))?);
            }
        }
        stream.converter.tune(&self.shaping);
        stream.converter.aligner.forget();
        stream.wide = self.wide(format);
        self.stream = Some(stream);
        self.shared.set_path(Some(path.clone()));
        self.path = Some(path);
        Ok(())
    }

    fn wide(&self, format: PcmFormat) -> bool {
        if format.is_raw() {
            return false;
        }
        let shared = &self.shared;
        let resampled = match shared.out_rate() {
            Aim::Fixed(rate) => rate != format.rate,
            aim => self.likely(format, aim) != format.rate,
        };
        let changed = changes_signal(
            self.gain(),
            &shared.equalizer(),
            shared.leveled(),
            resampled,
        );
        let moved = shared.shaping().speakers != Default::default()
            || shared.effect().is_on()
            || shared.ducks();
        widens(format, changed || moved || shared.room().is_some())
    }

    /// The rate the device gave a file like this one, or will be asked for first.
    fn likely(&self, format: PcmFormat, aim: Aim) -> u32 {
        let known = self.learned.iter().find(|l| l.0 == format.rate);
        known.map_or_else(|| rates(format, aim)[0], |l| l.1)
    }

    /// True when `stream` plays `format` as it is, without opening the device again: the same
    /// format, or one its resampler brings to the rate the device would get for it anyway.
    fn takes(&self, stream: &Stream, format: PcmFormat) -> bool {
        if format == stream.format {
            return true;
        }
        let raw = format.is_raw() || stream.format.is_raw();
        if raw || stream.resampler.is_none() || format.channels != stream.format.channels {
            return false;
        }
        let rate = match self.shared.out_rate() {
            Aim::Fixed(_) => stream.rate,
            aim => self.likely(format, aim),
        };
        // A file at the device's rate goes through untouched, if its bits fit.
        let bits = self.path.as_ref().map_or(0, |p| p.out_bits);
        let fits = format.rate != stream.rate || format.bits.is_some_and(|b| b <= bits);
        rate == stream.rate && fits && resample::supports(format.rate, stream.rate)
    }

    /// Goes on with a track in another format that `stream` takes, without a gap.
    fn switch(&mut self, stream: &mut Stream, format: PcmFormat) {
        if let Some(r) = &mut stream.resampler {
            r.switch(format.rate);
        }
        stream.format = format;
        stream.converter.source_bits = format.bits.unwrap_or(24);
        if let Some(path) = &mut self.path {
            path.source = format;
            self.shared.set_path(Some(path.clone()));
        }
    }

    /// Lets the last samples out of the resampler and of the room correction at the end of the
    /// queue.
    fn let_out(&mut self, stream: &mut Stream) {
        self.empty_resampler(stream);
        if stream.format.is_raw() {
            return;
        }
        let mut left = self.equalizer.tail() + stream.converter.aligner.tail();
        let channels = stream.format.channels as usize;
        // Something else may be asked for while this is heard.
        while left > 0
            && stream.started
            && !self.shared.paused.load(Acquire)
            && self.shared.generation.load(Acquire) == self.generation
            && stream.port.wait(200)
        {
            let Ok(space) = stream.port.space() else {
                return;
            };
            let frames = space.min(left);
            let silence = vec![0; frames * channels];
            self.bytes.clear();
            render(
                &mut self.equalizer,
                &mut stream.converter,
                true,
                &silence,
                channels,
                &mut self.level,
                &mut self.bytes,
            );
            left -= frames;
            if self.send(stream, space, None).is_err() {
                return;
            }
        }
    }

    fn empty_resampler(&mut self, stream: &mut Stream) {
        let Some(r) = &mut stream.resampler else {
            return;
        };
        r.finish();
        while stream.resampler.as_ref().is_some_and(|r| r.ready() > 0)
            && stream.started
            && stream.port.wait(200)
        {
            let Ok(space) = stream.port.space() else {
                return;
            };
            let status = self.fill(stream, space, false);
            if self.send(stream, space, status).is_err() {
                return;
            }
        }
    }

    /// Turns the sound down over 10 ms and lets that be heard, so that stopping does not click.
    /// Then the stream is stopped and empty.
    fn quiet(&mut self) {
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        if stream.started {
            let heard = self.fade(&mut stream).ok().flatten();
            stream.port.drain();
            if let Some(status) = heard {
                self.shared.set_status(status, self.generation);
            }
        }
        stream.stop();
        if let Some(r) = &mut stream.resampler {
            r.reset();
        }
        self.pushed = None;
        self.level = Level::default();
        self.stream = Some(stream);
    }

    fn fade(&mut self, stream: &mut Stream) -> Result<Option<Status>> {
        if stream.format.is_raw() {
            return Ok(None);
        }
        self.level.aim(0.0, stream.rate);
        let mut heard = None;
        for _ in 0..8 {
            if self.level.left == 0 || !stream.port.wait(200) {
                break;
            }
            let space = stream.port.space()?;
            let status = self.fill(stream, space.min(self.level.left), false);
            if space > 0 && status.is_none() {
                // Nothing left to turn down.
                break;
            }
            self.send(stream, space, status)?;
            heard = status.or(heard);
        }
        Ok(heard)
    }

    fn feed(&mut self) -> Result<()> {
        let Some(mut stream) = self.stream.take() else {
            return Ok(());
        };
        if stream.started && !stream.port.wait(1000) {
            return Err(anyhow!("o dispositivo parou de responder"));
        }
        let space = stream.port.space()?;
        let status = self.fill(&mut stream, space, true);
        self.send(&mut stream, space, status)?;
        self.stream = Some(stream);
        Ok(())
    }

    /// Converts up to `frames` frames of the current generation into `self.bytes`. With `follow`,
    /// the level moves to the volume and to each chunk's own level; otherwise it is fading.
    fn fill(&mut self, stream: &mut Stream, frames: usize, follow: bool) -> Option<Status> {
        let channels = stream.format.channels as usize;
        let mut bytes = std::mem::take(&mut self.bytes);
        bytes.clear();
        let mut left = frames;
        let mut status: Option<Status> = None;
        let version = self.shared.equalizer_version.load(Acquire);
        if version != self.equalizer_version {
            self.equalizer_version = version;
            self.equalizer.set(&self.shared.equalizer());
            self.equalizer.set_room(self.shared.room());
            self.shaping = self.shared.shaping();
            stream.converter.tune(&self.shaping);
        }
        let direct = self.used.as_ref().is_some_and(|id| is_direct(id));
        let volume = self.shared.heard_volume(direct);
        (self.equalizer).set_loudness(self.shaping.loudness.gains(volume));
        self.equalizer
            .prepare(stream.rate, stream.channels() as u16);
        // The sleep timer moves in steps of one fill, which the level glides over.
        let fade = self.shared.fade(std::time::Instant::now()) * self.shared.duck();
        while left > 0 {
            // What the resampler made goes first; it asks for more input below.
            if let Some(r) = &mut stream.resampler {
                let ready = r.ready().min(left);
                if ready > 0 {
                    let changes = r.changes() || self.mixed;
                    let part = r.take(ready);
                    let (eq, converter) = (&mut self.equalizer, &mut stream.converter);
                    render(
                        eq,
                        converter,
                        changes,
                        part,
                        channels,
                        &mut self.level,
                        &mut bytes,
                    );
                    left -= ready;
                    status = self.pushed.or(status);
                    continue;
                }
            }
            let same = match &self.current {
                Some(c) => {
                    !c.end && c.generation == self.generation && self.takes(stream, c.format)
                }
                None => false,
            };
            if !same {
                break;
            }
            let c = self.current.as_ref().expect("checked above");
            if c.format != stream.format {
                let format = c.format;
                self.switch(stream, format);
            }
            let c = self.current.as_ref().expect("checked above");
            stream.converter.probe.track(c.uid, &self.shared.readout);
            if follow {
                let gain = self.gain() * fade * c.level;
                self.level.aim(gain, stream.rate);
            }
            let rest = (c.samples.len() - self.offset) / channels;
            let take = match &stream.resampler {
                Some(r) => rest.min(r.wants(left)),
                None => rest.min(left),
            };
            let part = &c.samples[self.offset..self.offset + take * channels];
            match &mut stream.resampler {
                None if c.format.is_raw() => {
                    let way = c.format.dsd.unwrap_or_default();
                    stream.converter.raw(part, way, &mut bytes);
                    left -= take;
                }
                Some(r) => r.push(part),
                None => {
                    let (eq, converter) = (&mut self.equalizer, &mut stream.converter);
                    render(
                        eq,
                        converter,
                        c.mixed,
                        part,
                        channels,
                        &mut self.level,
                        &mut bytes,
                    );
                    left -= take;
                }
            }
            self.mixed = c.mixed;
            self.offset += take * channels;
            status = Some(Status {
                uid: c.uid,
                frame: c.start + ((self.offset / channels) as f64 * c.pace) as u64,
                rate: c.format.rate,
                turn: c.turn,
                pace: c.pace,
            });
            self.pushed = status;
            if self.offset >= c.samples.len() {
                self.current = None;
                // Same generation check as `refill`, without flushing in the middle of a block.
                if let Ok(next) = self.chunks.try_recv() {
                    self.current = Some(next);
                    self.offset = 0;
                }
            }
        }
        stream.converter.probe.publish(&self.shared.readout);
        self.bytes = bytes;
        status
    }

    /// Hands `self.bytes` to the device and says what is being heard.
    fn send(&mut self, stream: &mut Stream, space: usize, status: Option<Status>) -> Result<()> {
        if stream.exclusive && !stream.port.patient() {
            let missing = space.saturating_sub(self.bytes.len() / stream.frame_bytes());
            stream.silence(missing, &mut self.bytes);
        }
        if !self.bytes.is_empty() {
            stream.port.write(&self.bytes)?;
        }
        if let Some(mut s) = status {
            stream.start()?;
            self.fed = (self.generation, s.uid);
            // The device counts its own frames, at its own rate.
            let pending = stream.port.pending() * u64::from(s.rate) / u64::from(stream.rate);
            let pending = (pending as f64 * s.pace) as u64;
            s.frame = s.frame.saturating_sub(pending);
            self.shared.set_status(s, self.generation);
        }
        Ok(())
    }
}

/// What to tell the listener when the sound did not come back.
#[cfg(windows)]
fn why(error: &anyhow::Error) -> String {
    if let Some(trouble) = error.downcast_ref::<asio::Trouble>() {
        return format!("O driver ASIO não tocou: {trouble}. A música foi pausada.");
    }
    let busy = error.chain().any(|e| {
        let code = |w: &WasapiError| match w {
            WasapiError::Windows(w) => w.code().0 as u32,
            _ => 0,
        };
        e.downcast_ref().map(code) == Some(0x8889_000A)
    });
    if busy {
        "Outro programa está usando o dispositivo de som. A música foi pausada.".into()
    } else {
        "O dispositivo de som parou de responder. A música foi pausada.".into()
    }
}

/// What to tell the listener when the sound did not come back.
#[cfg(not(windows))]
fn why(error: &anyhow::Error) -> String {
    if let Some(trouble) = error.downcast_ref::<direct::Trouble>() {
        return trouble.said();
    }
    // The log is out of reach on a phone: the cause is shown, to be told to whoever can fix it.
    format!("O som do celular parou de responder. A música foi pausada. ({error:#})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::noise;
    use crate::player::{Play, test_control};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::Ordering::Release;
    use std::sync::mpsc::{self, SyncSender};

    fn convert(layout: Layout, source_bits: u32, gain: f64, samples: &[i32]) -> Vec<i32> {
        let mut c = converter(layout, source_bits);
        let mut out = Vec::new();
        c.push(samples, gain, &mut out);
        back(layout, &out)
    }

    fn converter(layout: Layout, source_bits: u32) -> Converter {
        Converter {
            layout,
            source_bits,
            equalized: false,
            rng: 1,
            dither: Dither::default(),
            errors: Vec::new(),
            channels: 1,
            makeup: 1.0,
            aligner: Aligner::default(),
            copies: 1,
            fold: None,
            probe: Probe::default(),
        }
    }

    fn back(layout: Layout, bytes: &[u8]) -> Vec<i32> {
        let n = layout.bytes();
        bytes
            .chunks(n)
            .map(|b| {
                let mut full = [0u8; 4];
                full[4 - n..].copy_from_slice(b);
                i32::from_le_bytes(full)
            })
            .collect()
    }

    #[test]
    fn full_volume_is_bit_perfect() {
        for (bits, store, valid) in [
            (16, 16, 16),
            (16, 24, 24),
            (24, 24, 24),
            (24, 32, 24),
            (24, 32, 32),
            (32, 32, 32),
        ] {
            let s = noise(5000, bits);
            assert_eq!(convert(Layout::Int { store, valid }, bits, 1.0, &s), s);
        }
    }

    #[test]
    fn volume_scales_without_overflow() {
        let s = vec![i32::MAX, i32::MIN, 0, 1 << 30];
        let out = convert(
            Layout::Int {
                store: 16,
                valid: 16,
            },
            24,
            0.5,
            &s,
        );
        for (a, b) in s.iter().zip(&out) {
            assert!((*a as f64 * 0.5 - *b as f64).abs() < 3.0 * 65536.0);
        }
        let loud = convert(
            Layout::Int {
                store: 16,
                valid: 16,
            },
            24,
            1.0,
            &s,
        );
        assert!(loud[0] > 0 && loud[1] < 0, "clipping wrapped around");
    }

    #[test]
    fn a_boosted_signal_counts_as_clipped_and_never_wraps_around() {
        let layout = Layout::Int {
            store: 32,
            valid: 32,
        };
        let mut c = converter(layout, 32);
        let readout = crate::meter::Readout::default();
        c.probe.track(1, &readout);
        let mut out = Vec::new();
        c.push(&vec![i32::MAX / 2 + 1000; 2 * 2205], 2.0, &mut out);
        c.probe.publish(&readout);
        assert!(back(layout, &out).iter().all(|&s| s == i32::MAX));
        assert_eq!(readout.clips(1), 2 * 2205);
        assert_eq!(readout.read().clipped, [true, true]);

        // An untouched file at the top was not clipped here.
        c.push(&[i32::MAX, i32::MIN], 1.0, &mut out);
        c.probe.publish(&readout);
        assert_eq!(readout.clips(1), 2 * 2205);
        // What the equalizer cut was clipped, even turned down afterwards.
        c.equalized = true;
        c.push(&[i32::MAX, 0], 0.5, &mut out);
        c.probe.publish(&readout);
        assert_eq!(readout.clips(1), 2 * 2205 + 1);
    }

    #[test]
    fn a_new_volume_glides_and_then_is_exact() {
        let layout = Layout::Int {
            store: 32,
            valid: 32,
        };
        let mut c = converter(layout, 32);
        let mut level = Level::default();
        let loud = 1 << 28;
        let mut out = Vec::new();
        level.aim(1.0, 44_100);
        c.write(&vec![loud; 2 * 1000], 2, &mut level, &mut out);
        let got = back(layout, &out);
        assert!(got[0] > 0 && got[0] < loud / 100, "{}", got[0]);
        assert!(got[..2 * 441].windows(2).all(|w| w[0] <= w[1]));
        assert!(got[2 * 440..].iter().all(|&s| s == loud));
        out.clear();
        level.aim(0.5, 44_100);
        c.write(&vec![loud; 2 * 1000], 2, &mut level, &mut out);
        let got = back(layout, &out);
        assert!(got[0] < loud && got[0] > loud / 10 * 9);
        assert!(got[2 * 441..].iter().all(|&s| s == loud / 2));
    }

    #[test]
    fn a_mono_file_can_go_out_as_stereo() {
        let mono = PcmFormat {
            rate: 44_100,
            channels: 1,
            bits: Some(16),
            dsd: None,
        };
        let all = candidates(mono, false);
        assert_eq!(all[0], (16, 16, 1));
        let last_mono = all.iter().rposition(|c| c.2 == 1).unwrap();
        let first_stereo = all.iter().position(|c| c.2 == 2).unwrap();
        assert!(last_mono < first_stereo && all.contains(&(16, 16, 2)));
        let stereo = PcmFormat {
            channels: 2,
            ..mono
        };
        assert!(candidates(stereo, false).iter().all(|c| c.2 == 2));

        let layout = Layout::Int {
            store: 16,
            valid: 16,
        };
        let mut c = Converter {
            copies: 2,
            fold: None,
            ..converter(layout, 16)
        };
        let mut out = Vec::new();
        c.push(&[1 << 16, 2 << 16], 1.0, &mut out);
        assert_eq!(back(layout, &out), [1 << 16, 1 << 16, 2 << 16, 2 << 16]);
    }

    #[test]
    fn a_changed_16_bit_file_asks_for_a_wider_container_first() {
        let cd = PcmFormat {
            rate: 44_100,
            channels: 2,
            bits: Some(16),
            dsd: None,
        };
        let flat = Equalizer::default();
        assert!(!changes_signal(1.0, &flat, false, false));
        assert!(changes_signal(0.5, &flat, false, false));
        assert!(changes_signal(1.0, &flat, true, false));
        assert!(
            changes_signal(1.0, &flat, false, true),
            "resampling changes it too"
        );
        let tilted = Equalizer {
            balance: 0.2,
            ..Default::default()
        };
        assert!(changes_signal(1.0, &tilted, false, false));
        let crossed = Equalizer {
            crossfeed: Crossfeed::Soft,
            ..Default::default()
        };
        assert!(changes_signal(1.0, &crossed, false, false));
        assert!(!widens(cd, false) && widens(cd, true));

        let untouched = candidates(cd, false);
        assert_eq!(untouched[0], (16, 16, 2));
        let changed = candidates(cd, true);
        assert_eq!(changed[0], (32, 24, 2));
        assert_eq!(
            changed.last(),
            Some(&(16, 16, 2)),
            "16 bits stays as the last resort"
        );

        let hi = PcmFormat {
            bits: Some(24),
            ..cd
        };
        assert!(!widens(hi, true));
    }

    /// Error against the exact scaled samples, in dB relative to full scale.
    fn noise_floor(layout: Layout, gain: f64, samples: &[i32]) -> f64 {
        let out = convert(layout, 16, gain, samples);
        let power = samples
            .iter()
            .zip(&out)
            .map(|(&s, &o)| (o as f64 - s as f64 * gain).powi(2))
            .sum::<f64>()
            / samples.len() as f64;
        10.0 * (power / 2_147_483_648f64.powi(2)).log10()
    }

    #[test]
    fn a_wider_container_keeps_quiet_volume_clean() {
        let samples: Vec<i32> = (0..20_000)
            .map(|i| ((i as f64 * 0.0627).sin() * 20_000.0) as i32 * 65536)
            .collect();
        let gain = 10f64.powf(-30.0 / 20.0);
        let narrow = noise_floor(
            Layout::Int {
                store: 16,
                valid: 16,
            },
            gain,
            &samples,
        );
        let wide = noise_floor(
            Layout::Int {
                store: 32,
                valid: 24,
            },
            gain,
            &samples,
        );
        assert!(
            wide < narrow - 40.0,
            "16 bits: {narrow:.1} dB, 24 bits: {wide:.1} dB"
        );
    }

    #[test]
    fn an_untouched_16_bit_file_stays_bit_exact() {
        let s = noise(5000, 16);
        let layout = Layout::Int {
            store: 16,
            valid: 16,
        };
        assert_eq!(convert(layout, 16, 1.0, &s), s);
        let cd = PcmFormat {
            rate: 44_100,
            channels: 2,
            bits: Some(16),
            dsd: None,
        };
        assert_eq!(candidates(cd, widens(cd, false))[0], (16, 16, 2));
    }

    #[test]
    fn bit_perfect_is_never_overstated() {
        let source = PcmFormat {
            rate: 96_000,
            channels: 2,
            bits: Some(24),
            dsd: None,
        };
        let path = SignalPath {
            device: String::new(),
            source,
            exclusive: true,
            out_bits: 24,
            out_rate: 96_000,
            out_channels: 2,
            fallback: None,
        };
        assert!(path.bit_perfect(true));
        assert!(!path.bit_perfect(false));
        assert!(
            !SignalPath {
                exclusive: false,
                ..path.clone()
            }
            .bit_perfect(true)
        );
        assert!(
            !SignalPath {
                out_bits: 16,
                ..path.clone()
            }
            .bit_perfect(true)
        );
        let lossy = PcmFormat {
            bits: None,
            ..source
        };
        assert!(
            !SignalPath {
                source: lossy,
                ..path
            }
            .bit_perfect(true)
        );
    }

    fn exclusive_path(bits: Option<u32>, out_bits: u32) -> SignalPath {
        SignalPath {
            device: "DAC".into(),
            source: PcmFormat {
                rate: 44_100,
                channels: 2,
                bits,
                dsd: None,
            },
            exclusive: true,
            out_bits,
            out_rate: 44_100,
            out_channels: 2,
            fallback: None,
        }
    }

    fn plain_chain() -> Chain {
        Chain {
            source: "FLAC 16 bits / 44,1 kHz".into(),
            lossy: false,
            replay_gain: None,
            equalized: false,
            crossfeed: Crossfeed::Off,
            gain: 1.0,
            cast: None,
            wireless: None,
            extras: Vec::new(),
            shaping: Shaping::default(),
        }
    }

    fn walk(path: Option<&SignalPath>, chain: &Chain) -> (Vec<(&'static str, Tone)>, String) {
        let all = stages(path, chain);
        let said = summary(path, chain, &all);
        (all.into_iter().map(|s| (s.name, s.tone)).collect(), said)
    }

    #[test]
    fn an_untouched_exclusive_path_is_all_bit_perfect() {
        let path = exclusive_path(Some(16), 16);
        let (all, said) = walk(Some(&path), &plain_chain());
        let names = [
            ("Fonte", Tone::Untouched),
            ("Modo exclusivo", Tone::Untouched),
            ("Saída", Tone::Untouched),
        ];
        assert_eq!(all, names);
        assert_eq!(said, "Bit-perfect");
    }

    #[test]
    fn the_crossfeed_is_a_stage_and_ends_bit_perfect() {
        let path = exclusive_path(Some(16), 16);
        let chain = Chain {
            crossfeed: Crossfeed::Normal,
            ..plain_chain()
        };
        let all = stages(Some(&path), &chain);
        assert_eq!(all[1].name, "Crossfeed (Padrão)");
        assert_eq!(all[1].tone, Tone::Changed);
        assert!(!path.bit_perfect(!chain.changes()));
        assert_eq!(
            summary(Some(&path), &chain, &all),
            "O som é alterado em 2 etapas"
        );
    }

    #[test]
    fn volume_on_a_24_bit_device_shows_volume_and_dither() {
        let path = exclusive_path(Some(24), 24);
        let chain = Chain {
            gain: 0.125,
            ..plain_chain()
        };
        let all = stages(Some(&path), &chain);
        assert_eq!(all[1].text, "50%, -18,1 dB");
        assert_eq!(all[2].text, "Dither TPDF para 24 bits");
        assert_eq!(all[2].tone, Tone::Changed);
        assert_eq!(
            summary(Some(&path), &chain, &all),
            "O som é alterado em 2 etapas"
        );
    }

    #[test]
    fn widening_16_bits_is_clean_and_not_dithered() {
        let path = exclusive_path(Some(16), 32);
        let chain = Chain {
            gain: 0.5,
            ..plain_chain()
        };
        let all = stages(Some(&path), &chain);
        assert_eq!(all[2].text, "16 → 32 bits, sem perda");
        assert_eq!(all[2].tone, Tone::Clean);
    }

    #[test]
    fn shared_mode_shows_the_mixer_and_its_rate() {
        let path = SignalPath {
            exclusive: false,
            out_bits: 32,
            out_rate: 48_000,
            ..exclusive_path(Some(16), 16)
        };
        let all = stages(Some(&path), &plain_chain());
        let mixer = &all[1];
        assert_eq!(mixer.name, "Mixer do Windows");
        assert!(mixer.text.starts_with("48 kHz"), "{}", mixer.text);
        assert_eq!(mixer.tone, Tone::Changed);
        assert_eq!(all.len(), 3, "no bit conversion in shared mode");
        let said = summary(Some(&path), &plain_chain(), &all);
        assert_eq!(said, "O som é alterado em 1 etapa");
    }

    #[test]
    fn replay_gain_is_a_stage_of_its_own() {
        let path = exclusive_path(Some(24), 24);
        let chain = Chain {
            replay_gain: Some(-6.5),
            ..plain_chain()
        };
        let (all, said) = walk(Some(&path), &chain);
        assert_eq!(all[1], ("Volume igual", Tone::Changed));
        assert_eq!(all[2], ("Conversão de bits", Tone::Changed));
        assert_eq!(said, "O som é alterado em 2 etapas");
    }

    #[test]
    fn the_stages_come_in_the_order_the_sound_goes_through_them() {
        let path = SignalPath {
            out_rate: 96_000,
            ..exclusive_path(Some(16), 24)
        };
        let chain = Chain {
            replay_gain: Some(-3.0),
            equalized: true,
            crossfeed: Crossfeed::Strong,
            gain: 0.5,
            ..plain_chain()
        };
        let (all, said) = walk(Some(&path), &chain);
        let names: Vec<&str> = all.iter().map(|s| s.0).collect();
        let wanted = [
            "Fonte",
            "Reamostragem",
            "Equalizador / Balanço",
            "Crossfeed (Forte)",
            "Volume igual",
            "Volume",
            "Conversão de bits",
            "Modo exclusivo",
            "Saída",
        ];
        assert_eq!(names, wanted);
        assert_eq!(said, "O som é alterado em 6 etapas");
    }

    #[test]
    fn a_lossy_file_is_marked_at_the_source_and_never_bit_perfect() {
        let path = exclusive_path(None, 24);
        let chain = Chain {
            lossy: true,
            ..plain_chain()
        };
        let (all, said) = walk(Some(&path), &chain);
        assert_eq!(all[0], ("Fonte", Tone::Changed));
        assert_ne!(said, "Bit-perfect");
    }

    #[test]
    fn the_codec_of_the_headphones_comes_last() {
        let path = SignalPath {
            exclusive: false,
            ..exclusive_path(Some(16), 32)
        };
        let chain = Chain {
            wireless: Some("LDAC · 96 kHz / 24 bits".into()),
            ..plain_chain()
        };
        let (all, said) = walk(Some(&path), &chain);
        assert_eq!(all.last(), Some(&("Bluetooth", Tone::Changed)));
        assert_eq!(said, "O som é alterado em 2 etapas");
    }

    #[test]
    fn casting_goes_from_the_file_over_the_network() {
        let chain = Chain {
            cast: Some("Sala".into()),
            gain: 0.3,
            ..plain_chain()
        };
        let all = stages(None, &chain);
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].text, "Pela rede para Sala");
    }

    #[test]
    fn rates_read_naturally() {
        assert_eq!(khz(44_100), "44,1");
        assert_eq!(khz(96_000), "96");
    }

    #[test]
    fn the_output_thread_can_go_first() {
        assert!(std::thread::spawn(go_first).join().unwrap());
    }

    /// Plays one second, in milliseconds, through a mixer that begins only with a full buffer.
    /// The audio comes in parts of 100 ms, one every `every` ms. Gives when all was taken.
    fn through_the_android_mixer(every: u64) -> Option<u64> {
        const SIZE: usize = 250;
        let begin = Instant::now();
        let mut pace = Pace::default();
        pace.started(0);
        let (mut written, mut taken, mut active) = (0usize, 0usize, false);
        for ms in 0..5_000u64 {
            let now = begin + Duration::from_millis(ms);
            let come = (100 * (ms / every + 1) as usize).min(1_000);
            pace.see(taken as i64, now);
            let free = SIZE - (written - taken);
            if pace.wants(free, SIZE, now) {
                // At the end the port writes silence, which fills the buffer as well.
                let rest = if come == 1_000 { 1_500 } else { come } - written;
                written += rest.min(free);
            }
            active |= written - taken == SIZE;
            if active && ms % 20 == 0 {
                taken += (written - taken).min(20);
                active = written > taken;
            }
            if taken >= 1_000 {
                return Some(ms);
            }
        }
        None
    }

    #[test]
    fn a_mixer_that_waits_for_a_full_buffer_gets_one() {
        // A fast file, one just fast enough, and a slow network, on which the buffer runs dry.
        for every in [1, 90, 130, 250] {
            assert!(
                through_the_android_mixer(every).is_some(),
                "the sound stopped with a part every {every} ms"
            );
        }
        assert!(through_the_android_mixer(1).unwrap() < 1_100);
    }

    #[test]
    fn a_full_buffer_that_does_not_move_wants_nothing() {
        let now = Instant::now();
        let mut pace = Pace::default();
        pace.started(500);
        assert!(!pace.wants(0, 250, now));
        assert!(pace.wants(10, 250, now), "not playing yet");
        pace.see(520, now);
        assert!(!pace.wants(10, 250, now), "it plays, and has enough");
        assert!(pace.wants(125, 250, now));
        assert!(pace.wants(10, 250, now + Pace::STILL), "it ran dry");
    }

    /// Devices that only exist in a test, with one stream that keeps what it gets.
    #[derive(Default)]
    struct Sound {
        active: Vec<&'static str>,
        default: Option<&'static str>,
        opened: Vec<String>,
        /// Interleaved samples, as the device got them.
        heard: Vec<i32>,
        failing: bool,
        panicking: bool,
        /// Opened streams say exclusive mode was not available.
        fallback: bool,
        /// Rates taken in exclusive mode; none for shared mode only.
        rates: Vec<u32>,
        /// They are taken in shared mode, as on Android.
        shared: bool,
        /// Asked for a wide container, by stream opened.
        wide: Vec<bool>,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Sound>>);

    impl Fake {
        fn with(active: &[&'static str], default: &'static str) -> Fake {
            let fake = Fake::default();
            fake.set(|s| {
                s.active = active.to_vec();
                s.default = Some(default);
            });
            fake
        }

        fn set(&self, change: impl FnOnce(&mut Sound)) {
            change(&mut self.0.borrow_mut());
        }

        fn opened(&self) -> Vec<String> {
            self.0.borrow().opened.clone()
        }

        fn heard(&self) -> Vec<i32> {
            self.0.borrow().heard.clone()
        }
    }

    impl Devices for Fake {
        fn default_id(&self) -> Option<String> {
            self.0.borrow().default.map(String::from)
        }

        fn is_active(&self, id: &str) -> bool {
            self.0.borrow().active.contains(&id)
        }

        fn shared_takes_rates(&self) -> bool {
            self.0.borrow().shared
        }

        fn open(
            &self,
            id: &str,
            format: PcmFormat,
            _: bool,
            wide: bool,
            rates: &[u32],
        ) -> Result<(Stream, SignalPath)> {
            self.0.borrow_mut().opened.push(id.into());
            let taken = self.0.borrow().rates.clone();
            let accepts = |_, _, _, rate| taken.contains(&rate).then_some(());
            let chosen = choose(format, wide, rates, accepts);
            let exclusive = chosen.is_some() && !self.0.borrow().shared;
            let rate = chosen.map_or(format.rate, |c| c.3);
            let wide = chosen.is_some_and(|c| c.0 > 16) && format.bits == Some(16);
            self.0.borrow_mut().wide.push(wide);
            let layout = Layout::Int {
                store: 32,
                valid: 32,
            };
            let stream = Stream {
                port: Box::new(self.clone()),
                format,
                rate,
                resampler: None,
                converter: converter(layout, 32),
                exclusive: false,
                fallback: self.0.borrow().fallback,
                wide: false,
                started: false,
            };
            let path = SignalPath {
                device: id.into(),
                source: format,
                exclusive,
                out_bits: 32,
                out_rate: rate,
                out_channels: 2,
                fallback: None,
            };
            Ok((stream, path))
        }
    }

    impl Port for Fake {
        fn wait(&self, _: u32) -> bool {
            true
        }

        fn space(&self) -> Result<usize> {
            Ok(480)
        }

        fn write(&self, bytes: &[u8]) -> Result<()> {
            let (failing, panicking) = {
                let s = self.0.borrow();
                (s.failing, s.panicking)
            };
            assert!(!panicking, "a driver met something it did not expect");
            if failing {
                return Err(anyhow!("the stream was lost"));
            }
            let samples = bytes
                .chunks(4)
                .map(|b| i32::from_le_bytes(b.try_into().unwrap()));
            self.0.borrow_mut().heard.extend(samples);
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

    fn engine(sound: &Fake) -> (Engine, SyncSender<Chunk>, Receiver<Play>) {
        let (control, commands) = test_control();
        let (tx, chunks) = mpsc::sync_channel(64);
        let mut engine = Engine::new(control, chunks, Box::new(sound.clone()));
        engine.settle = Duration::ZERO;
        engine.retry_wait = Duration::from_millis(1);
        engine.shared.paused.store(false, Release);
        (engine, tx, commands)
    }

    const CD: PcmFormat = PcmFormat {
        rate: 44_100,
        channels: 2,
        bits: Some(16),
        dsd: None,
    };

    #[test]
    fn many_channels_become_two_that_never_get_too_loud() {
        for channels in 3..=8u16 {
            let mut fold = Fold::new(channels);
            fold.run(&vec![i32::MAX; channels.into()]);
            let loudest = fold.out[0].max(fold.out[1]);
            assert!(loudest >= i32::MAX - 1, "{channels}: {loudest}");
        }
        // Left, right, centre, subwoofer and the two at the back.
        let mut fold = Fold::new(6);
        let one = |c: usize, fold: &mut Fold| {
            let mut frame = [0; 6];
            frame[c] = 1 << 24;
            fold.run(&frame);
            [fold.out[0], fold.out[1]].map(|s| (f64::from(s) / f64::from(1 << 24) * 2.4142).abs())
        };
        let near = |a: [f64; 2], b: [f64; 2]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.001);
        assert!(near(one(0, &mut fold), [1.0, 0.0]));
        assert!(near(one(2, &mut fold), [0.707, 0.707]));
        assert!(near(one(3, &mut fold), [0.0, 0.0]));
        assert!(near(one(5, &mut fold), [0.0, 0.707]));
        // The device is asked for all of them first, then for two, with room for the change.
        let surround = PcmFormat { channels: 6, ..CD };
        let asked = candidates(surround, false);
        assert_eq!((asked[0], asked[4]), ((16, 16, 6), (32, 24, 2)));
    }

    #[test]
    fn dsd_is_never_resampled_nor_offered_in_fewer_bits() {
        let dop = PcmFormat {
            rate: 176_400,
            bits: Some(24),
            dsd: Some(Way::Dop),
            ..CD
        };
        assert_eq!(rates(dop, Aim::Fixed(96_000)), [176_400]);
        assert_eq!(rates(dop, Aim::Up(384_000)), [176_400]);
        assert!(candidates(dop, true).iter().all(|c| c.1 >= 24));
        let mut path = exclusive_path(Some(24), 24);
        (path.source, path.out_rate) = (dop, 176_400);
        let (all, said) = walk(Some(&path), &plain_chain());
        assert_eq!(all[1], ("DSD", Tone::Untouched));
        assert_eq!(said, "Bit-perfect");
        let output = stages(Some(&path), &plain_chain()).pop().unwrap();
        assert!(output.text.ends_with(": DSD64"), "{}", output.text);
        path.source.dsd = Some(Way::Pcm);
        assert!(!path.bit_perfect(true));
    }

    const LOUD: i32 = 1 << 28;

    fn chunk(generation: u64, uid: u64, frames: usize) -> Chunk {
        Chunk {
            generation,
            uid,
            turn: 0,
            format: PcmFormat {
                rate: 44_100,
                channels: 2,
                bits: Some(32),
                dsd: None,
            },
            start: 0,
            samples: vec![LOUD; 2 * frames],
            level: 1.0,
            end: false,
            mixed: false,
            pace: 1.0,
        }
    }

    fn generation(engine: &Engine) -> u64 {
        engine.shared.generation.load(Acquire)
    }

    #[test]
    fn each_track_gets_its_own_level_without_a_jump() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, _commands) = engine(&sound);
        tx.send(chunk(0, 1, 4410)).unwrap();
        tx.send(Chunk {
            level: 0.5,
            ..chunk(0, 2, 4410)
        })
        .unwrap();
        while sound.heard().len() < 2 * 8820 {
            e.turn();
        }
        let heard = sound.heard();
        assert!(heard[2 * 441..2 * 4410].iter().all(|&s| s == LOUD));
        let next = &heard[2 * 4410..];
        assert!(
            next[..2 * 442].windows(2).all(|w| w[0] >= w[1]),
            "it jumped"
        );
        assert!(next[2 * 441..].iter().all(|&s| s == LOUD / 2));
    }

    #[test]
    fn the_sleep_timer_turns_the_sound_down_without_touching_the_volume() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, _commands) = engine(&sound);
        let halfway = std::time::Instant::now() + crate::sleep::FADE / 2;
        *e.shared.fade_end.lock().unwrap() = Some(halfway);
        tx.send(chunk(0, 1, 4410)).unwrap();
        while sound.heard().len() < 2 * 4410 {
            e.turn();
        }
        // An eighth: the cube of a half. Time goes on a little meanwhile.
        let eighth = LOUD as f64 / 8.0;
        let heard = sound.heard();
        assert!(heard[2 * 441..].iter().all(|&s| {
            let s = s as f64;
            s <= eighth && s > eighth * 0.99
        }));
        *e.shared.fade_end.lock().unwrap() = Some(std::time::Instant::now());
        tx.send(chunk(0, 1, 4410)).unwrap();
        while sound.heard().len() < 2 * 8820 {
            e.turn();
        }
        assert!(sound.heard()[2 * 5000..].iter().all(|&s| s == 0));
        assert_eq!(e.shared.gain(), 1.0);
    }

    #[test]
    fn the_meters_measure_what_the_device_gets_and_fall_silent_on_pause() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, _commands) = engine(&sound);
        tx.send(Chunk {
            level: 16.0,
            ..chunk(0, 1, 4410)
        })
        .unwrap();
        while sound.heard().len() < 2 * 4000 {
            e.turn();
        }
        let r = e.shared.readout.read();
        assert!(r.peak.iter().all(|&p| p > 0.99), "{r:?}");
        assert!(e.shared.readout.clips(1) > 2 * 3000);
        assert_eq!(e.shared.readout.clips(2), 0);

        e.shared.paused.store(true, Release);
        std::thread::current().unpark();
        e.turn();
        assert!(e.shared.readout.read().is_silent());
    }

    #[test]
    fn the_chosen_device_is_used_only_while_it_is_active() {
        let sound = Fake::with(&["dac", "speakers"], "speakers");
        assert_eq!(wanted(&sound, Some("dac")).as_deref(), Some("dac"));
        assert_eq!(wanted(&sound, None).as_deref(), Some("speakers"));
        sound.set(|s| s.active = vec!["speakers"]);
        assert_eq!(wanted(&sound, Some("dac")).as_deref(), Some("speakers"));
        assert_eq!(change("dac", true, Some("dac")), Change::Stay);
        assert_eq!(change("dac", true, Some("speakers")), Change::Move);
        assert_eq!(change("dac", false, Some("speakers")), Change::Lost);
    }

    #[test]
    fn a_driver_without_the_volume_of_windows_begins_low() {
        let sound = Fake::with(&["asio:dac", "speakers"], "speakers");
        let (mut e, tx, _commands) = engine(&sound);
        e.shared.choose_output("asio:dac");
        for _ in 0..3 {
            tx.send(chunk(0, 1, 4410)).unwrap();
        }
        while sound.heard().len() < 8820 {
            e.turn();
        }
        assert_eq!(sound.opened(), ["asio:dac"]);
        let most = (f64::from(LOUD) * 0.0081) as i32;
        let heard = sound.heard();
        assert!(heard.iter().all(|&s| s <= most), "it was loud");
        assert!(heard.iter().any(|&s| s > most / 2), "it was silent");
    }

    #[test]
    fn sound_fades_in_and_out_but_not_between_tracks() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, _commands) = engine(&sound);
        tx.send(chunk(0, 1, 4410)).unwrap();
        tx.send(chunk(0, 2, 4410)).unwrap();
        while sound.heard().len() < 2 * 8000 {
            e.turn();
        }
        let heard = sound.heard();
        assert!(heard[0] < LOUD / 100, "it did not fade in");
        assert!(heard[..2 * 441].windows(2).all(|w| w[0] <= w[1]));
        assert!(heard[2 * 440..].iter().all(|&s| s == LOUD), "not untouched");

        e.shared.paused.store(true, Release);
        std::thread::current().unpark();
        e.turn();
        let fade = sound.heard()[heard.len()..].to_vec();
        assert_eq!(fade.len(), 2 * 441);
        assert!(fade[0] > LOUD / 10 * 9 && fade[fade.len() - 1] == 0);
        assert!(fade.windows(2).all(|w| w[0] >= w[1]), "it did not fade out");
    }

    #[test]
    fn a_lost_stream_comes_back_while_its_device_is_there() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, commands) = engine(&sound);
        tx.send(chunk(0, 7, 44_100)).unwrap();
        e.turn();
        sound.set(|s| s.failing = true);
        e.turn();
        let again = commands.try_recv().expect("it did not try again");
        assert_eq!(again.uid, 7);
        assert!(!e.shared.paused.load(Acquire));

        // Gone: no sound from somewhere else, and the listener is told.
        sound.set(|s| s.active.clear());
        tx.send(chunk(again.generation, 7, 44_100)).unwrap();
        e.turn();
        assert!(e.shared.paused.load(Acquire));
        assert_eq!(e.shared.error().as_deref(), Some(LOST));
        assert!(commands.try_recv().is_err());
        assert_eq!(sound.opened(), ["a"]);
    }

    #[test]
    fn a_panic_in_the_output_pauses_with_a_message() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.panicking = true);
        let (mut e, tx, _commands) = engine(&sound);
        for _ in 0..=RETRIES {
            assert!(!e.shared.paused.load(Acquire));
            tx.send(chunk(generation(&e), 7, 4410)).unwrap();
            e.turn();
        }
        assert!(
            e.shared.paused.load(Acquire),
            "it says it plays, in silence"
        );
        assert!(e.shared.error().is_some());
    }

    #[test]
    fn the_default_device_is_followed_while_the_old_one_is_there() {
        let sound = Fake::with(&["a", "b"], "a");
        let (mut e, tx, commands) = engine(&sound);
        tx.send(chunk(0, 7, 44_100)).unwrap();
        e.turn();
        sound.set(|s| s.default = Some("b"));
        e.shared.devices.fetch_add(1, AcqRel);
        e.turn();
        let again = commands.try_recv().expect("it did not move");
        tx.send(chunk(again.generation, 7, 44_100)).unwrap();
        e.turn();
        assert_eq!(sound.opened(), ["a", "b"]);

        // The new one is unplugged and the old one is the default again: silence, not speakers.
        sound.set(|s| {
            s.active = vec!["a"];
            s.default = Some("a");
        });
        e.shared.devices.fetch_add(1, AcqRel);
        e.turn();
        assert!(e.shared.paused.load(Acquire));
        assert_eq!(e.shared.error().as_deref(), Some(LOST));
        assert_eq!(sound.opened(), ["a", "b"]);
    }

    #[test]
    fn exclusive_mode_is_tried_again_for_another_track() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.fallback = true);
        let (mut e, tx, _commands) = engine(&sound);
        tx.send(chunk(0, 1, 44_100)).unwrap();
        e.turn();
        // A seek keeps the stream.
        let seek = e.shared.generation.fetch_add(1, AcqRel) + 1;
        tx.send(chunk(seek, 1, 44_100)).unwrap();
        e.turn();
        assert_eq!(sound.opened().len(), 1);
        let other = e.shared.generation.fetch_add(1, AcqRel) + 1;
        tx.send(chunk(other, 2, 44_100)).unwrap();
        e.turn();
        assert_eq!(sound.opened().len(), 2);
    }

    #[test]
    fn rates_follow_the_family_of_the_file_then_the_highest() {
        let rates = |rate, chosen: Option<u32>| rates(PcmFormat { rate, ..CD }, chosen.into());
        let cd = [44_100, 88_200, 176_400, 192_000, 96_000, 48_000];
        assert_eq!(rates(44_100, None), cd);
        let video = [48_000, 96_000, 192_000, 176_400, 88_200, 44_100];
        assert_eq!(rates(48_000, None), video);
        assert_eq!(rates(44_100, Some(96_000))[..3], [96_000, 192_000, 48_000]);
        assert_eq!(
            rates(44_056, None),
            [44_056],
            "an odd rate is not resampled"
        );
        assert_eq!(rates(44_056, Some(96_000)), [44_056]);
    }

    #[test]
    fn upsampling_doubles_the_rate_of_the_file_as_far_as_the_device_goes() {
        let rates = |rate, most| super::rates(PcmFormat { rate, ..CD }, Aim::Up(most));
        assert_eq!(
            rates(44_100, 384_000)[..4],
            [352_800, 176_400, 88_200, 44_100]
        );
        assert_eq!(rates(48_000, 192_000)[..3], [192_000, 96_000, 48_000]);
        assert_eq!(rates(192_000, 96_000)[0], 192_000, "it never goes down");
        for (i, r) in UPS.into_iter().enumerate() {
            assert_eq!(rates(48_000, r)[0], 96_000 << i);
        }

        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.rates = vec![44_100, 48_000, 88_200, 96_000]);
        let (mut e, tx, _commands) = engine(&sound);
        e.shared.set_out_rate(Aim::Up(192_000));
        tx.send(tone_chunk(0, 1, 44_100, 8_820)).unwrap();
        let heard = play_until(&mut e, &sound, 2 * 16_000);
        let path = e.path.clone().unwrap();
        assert_eq!((path.source.rate, path.out_rate), (44_100, 88_200));
        assert_eq!(sound.0.borrow().wide, [true], "only 16 bits of the result");
        let ideal = tone(88_200, 16_000);
        let worst = (2 * 882..ideal.len())
            .map(|i| (f64::from(heard[i]) - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(worst < 0.01 * 2_147_483_648.0, "{worst}");
        // The next one has another family, and the device opens again for it.
        tx.send(tone_chunk(0, 2, 48_000, 9_600)).unwrap();
        for _ in 0..10_000 {
            if e.path.as_ref().is_some_and(|p| p.source.rate == 48_000) {
                break;
            }
            e.turn();
        }
        let path = e.path.clone().unwrap();
        assert_eq!((path.source.rate, path.out_rate), (48_000, 96_000));
    }

    /// A 1 kHz tone at half of full scale, in 16 bits.
    fn tone(rate: u32, frames: usize) -> Vec<i32> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / f64::from(rate);
                let s = ((2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 16_384.0) as i32;
                [s << 16, s << 16]
            })
            .collect()
    }

    fn tone_chunk(generation: u64, uid: u64, rate: u32, frames: usize) -> Chunk {
        Chunk {
            format: PcmFormat {
                rate,
                channels: 2,
                bits: Some(16),
                dsd: None,
            },
            samples: tone(rate, frames),
            ..chunk(generation, uid, 0)
        }
    }

    fn play_until(e: &mut Engine, sound: &Fake, samples: usize) -> Vec<i32> {
        for _ in 0..10_000 {
            if sound.heard().len() >= samples {
                break;
            }
            e.turn();
        }
        sound.heard()
    }

    #[test]
    fn the_original_rate_on_a_device_that_takes_it_stays_bit_exact() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.rates = vec![44_100, 96_000]);
        let (mut e, tx, _commands) = engine(&sound);
        let samples = noise(2 * 4410, 32);
        tx.send(Chunk {
            samples: samples.clone(),
            ..chunk(0, 1, 0)
        })
        .unwrap();
        let heard = play_until(&mut e, &sound, samples.len());
        assert_eq!(heard[2 * 441..], samples[2 * 441..], "not bit-exact");
        let path = e.path.clone().unwrap();
        assert!(path.exclusive && path.bit_perfect(true));
        assert!(e.stream.as_ref().unwrap().resampler.is_none());
    }

    /// A 1 kHz tone in 24 bits, turned into 16 bits with this dither, at 48 kHz.
    fn to_16_bits(dither: Dither) -> (Vec<f64>, Vec<f64>) {
        let layout = Layout::Int {
            store: 16,
            valid: 16,
        };
        let mut converter = converter(layout, 24);
        converter.dither = dither;
        converter.equalized = true;
        converter.channels = 2;
        let tone: Vec<f64> = (0..48_000)
            .map(|i| (f64::from(i) / 48.0 * std::f64::consts::TAU).sin() * 0.001)
            .collect();
        let samples: Vec<i32> = (tone.iter())
            .flat_map(|s| [(s * 2f64.powi(31)) as i32, 0])
            .collect();
        let mut out = Vec::new();
        converter.push(&samples, 1.0, &mut out);
        let left = (out.chunks(4)).map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])));
        (tone, left.collect())
    }

    /// How loud the error is from `low` to `high` Hz, in decibels.
    fn error_at(dither: Dither, low: usize, high: usize) -> f64 {
        use rustfft::num_complex::Complex;
        let (tone, heard) = to_16_bits(dither);
        let mut error: Vec<Complex<f64>> = (tone.iter().zip(&heard))
            .map(|(t, h)| Complex::new(h - t * 32_768.0, 0.0))
            .collect();
        let size = error.len();
        (rustfft::FftPlanner::new().plan_fft_forward(size)).process(&mut error);
        let power: f64 = error[low..high].iter().map(|c| c.norm_sqr()).sum();
        10.0 * (power / (high - low) as f64).log10()
    }

    #[test]
    fn each_dither_puts_its_noise_where_it_says() {
        // The ear hears best around 4 kHz.
        let [plain, high, shaped] =
            [Dither::Tpdf, Dither::High, Dither::Shaped].map(|d| error_at(d, 2000, 5000));
        assert!(high < plain - 3.0, "{high} {plain}");
        assert!(shaped < plain - 15.0, "{shaped} {plain}");
        let top = |d| error_at(d, 18_000, 23_000);
        assert!(top(Dither::Shaped) > top(Dither::Tpdf) + 10.0);
        // Without any, the error follows the music as harmonics; with it, none stands out.
        let harmonics = |d| error_at(d, 2999, 3002) - error_at(d, 3100, 3900);
        assert!(
            harmonics(Dither::None) > 20.0,
            "{}",
            harmonics(Dither::None)
        );
        assert!(
            harmonics(Dither::Tpdf) < 10.0,
            "{}",
            harmonics(Dither::Tpdf)
        );
    }

    #[test]
    fn the_delay_and_the_loudness_reach_the_device_and_leave_again() {
        let sound = Fake::with(&["a"], "a");
        let (mut e, tx, _commands) = engine(&sound);
        let mut shaping = Shaping::default();
        shaping.speakers.delay[1] = 10.0;
        e.shared.last_steps(shaping, 1.0);
        tx.send(chunk(0, 1, 44_100)).unwrap();
        let heard = play_until(&mut e, &sound, 2 * 22_050);
        let first = |side: usize| (heard.iter().skip(side).step_by(2)).position(|&s| s != 0);
        let (left, right) = (first(0).unwrap(), first(1).unwrap());
        assert!((440..=442).contains(&(right - left)), "{left} {right}");

        // At a low volume the bass grows, and the sum stays under what full volume gives.
        let mut shaping = Shaping::default();
        shaping.loudness.on = true;
        e.shared.last_steps(shaping, 0.001);
        let next = e.shared.generation.fetch_add(1, AcqRel) + 1;
        let start = sound.heard().len();
        tx.send(chunk(next, 2, 4 * 44_100)).unwrap();
        let heard = play_until(&mut e, &sound, start + 2 * 4 * 44_000);
        let last = f64::from(heard[heard.len() - 2]) / f64::from(LOUD);
        let [bass, _] = e.shaping.loudness.gains(0.1);
        assert!(bass > 5.0, "{bass}");
        let want = 0.001 * 10f64.powf(f64::from(bass) / 20.0);
        assert!((last / want - 1.0).abs() < 0.05, "{last} {want}");
    }

    #[test]
    fn a_subwoofer_gets_its_own_channel_and_the_others_stay_silent() {
        let layout = Layout::Int {
            store: 32,
            valid: 32,
        };
        let mut converter = converter(layout, 32);
        let place = speakers::Layout::of(6, 0x3F);
        converter.aligner = Aligner::new(48_000, 2, place);
        let mut shaping = Shaping::default();
        shaping.speakers.sub = true;
        converter.tune(&shaping);
        converter.aligner.forget();
        assert_eq!(converter.frame_bytes(2), 24);
        let bass: Vec<i32> = (0..48_000)
            .flat_map(|i| {
                let s = (f64::from(i) / 48_000.0 * 30.0 * std::f64::consts::TAU).sin();
                [(s * 5e8) as i32; 2]
            })
            .collect();
        let mut equalizer = crate::eq::Processor::default();
        equalizer.prepare(48_000, 2);
        let mut out = Vec::new();
        let mut level = Level {
            target: 1.0,
            now: 1.0,
            ..Level::default()
        };
        render(
            &mut equalizer,
            &mut converter,
            false,
            &bass,
            2,
            &mut level,
            &mut out,
        );
        assert_eq!(out.len(), 48_000 * 24);
        let samples: Vec<i32> = (out.chunks(4))
            .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let loudest = |c: usize| {
            let all = samples[6 * 24_000..].iter().skip(c).step_by(6);
            all.map(|s| s.unsigned_abs()).max().unwrap()
        };
        assert!(
            loudest(3) > 10 * loudest(0),
            "{} {}",
            loudest(3),
            loudest(0)
        );
        assert_eq!([loudest(2), loudest(4), loudest(5)], [0; 3]);
    }

    #[test]
    fn a_device_that_refuses_44_1_gets_88_2_and_resampled_sound() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.rates = vec![48_000, 88_200, 96_000]);
        let (mut e, tx, _commands) = engine(&sound);
        tx.send(tone_chunk(0, 1, 44_100, 22_050)).unwrap();
        let heard = play_until(&mut e, &sound, 2 * 40_000);
        let path = e.path.clone().unwrap();
        assert_eq!(path.out_rate, 88_200);
        assert_eq!(
            sound.0.borrow().wide,
            [true],
            "no wide container for changed samples"
        );
        let all = stages(Some(&path), &plain_chain());
        assert_eq!(all[1].name, "Reamostragem");
        assert_eq!(all[1].text, "44,1 → 88,2 kHz, fase linear");
        assert_eq!(all[1].tone, Tone::Changed);
        assert_ne!(summary(Some(&path), &plain_chain(), &all), "Bit-perfect");

        // The same tone, twice as many samples, after the fade in.
        let ideal = tone(88_200, 40_000);
        let worst = (2 * 882..2 * 40_000)
            .map(|i| (f64::from(heard[i]) - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(worst < 2e-4 * 2_147_483_648.0, "{worst}");
    }

    #[test]
    fn a_chosen_rate_also_counts_in_the_shared_mode_of_android() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| (s.rates, s.shared) = (vec![44_100, 48_000, 96_000], true));
        let (mut e, tx, _commands) = engine(&sound);
        // Each file at its own rate: nothing is resampled here.
        tx.send(tone_chunk(0, 1, 44_100, 8_820)).unwrap();
        play_until(&mut e, &sound, 2 * 8_000);
        assert!(e.stream.as_ref().unwrap().resampler.is_none());
        assert_eq!(e.path.clone().unwrap().out_rate, 44_100);

        e.shared.set_out_rate(Some(48_000));
        e.shared.config_version.fetch_add(1, AcqRel);
        let again = e.shared.generation.fetch_add(1, AcqRel) + 1;
        e.turn();
        sound.set(|s| s.heard.clear());
        tx.send(tone_chunk(again, 1, 44_100, 8_820)).unwrap();
        tx.send(tone_chunk(again, 2, 96_000, 19_200)).unwrap();
        let heard = play_until(&mut e, &sound, 2 * 18_000);
        assert_eq!(
            sound.opened(),
            ["a", "a"],
            "opened again between the tracks"
        );
        let path = e.path.clone().unwrap();
        assert!(!path.exclusive);
        assert_eq!((path.source.rate, path.out_rate), (96_000, 48_000));
        let ideal = tone(48_000, 18_000);
        let worst = (2 * 480..2 * 18_000)
            .map(|i| (f64::from(heard[i]) - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(worst < 0.01 * 2_147_483_648.0, "{worst}");
    }

    #[test]
    fn tracks_at_two_rates_go_on_at_the_chosen_rate_without_opening_again() {
        let sound = Fake::with(&["a"], "a");
        sound.set(|s| s.rates = vec![96_000]);
        let (mut e, tx, _commands) = engine(&sound);
        e.shared.set_out_rate(Some(96_000));
        tx.send(tone_chunk(0, 1, 44_100, 8_820)).unwrap();
        tx.send(tone_chunk(0, 2, 48_000, 9_600)).unwrap();
        let heard = play_until(&mut e, &sound, 2 * 37_500);
        assert_eq!(sound.opened(), ["a"], "opened again between the tracks");
        let path = e.path.clone().unwrap();
        assert_eq!((path.source.rate, path.out_rate), (48_000, 96_000));
        // The first track ends after whole cycles, so the second one continues its tone: a gap
        // or a lost stretch at the join would put it out of step.
        let ideal = tone(96_000, 37_500);
        let worst = (2 * 960..ideal.len())
            .map(|i| (f64::from(heard[i]) - f64::from(ideal[i])).abs())
            .fold(0.0, f64::max);
        assert!(worst < 0.01 * 2_147_483_648.0, "{worst} off at the join");
    }
}
