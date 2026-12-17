//! The USB DACs the app can drive by itself, for the screens: which are there, whether the app may
//! use them, their rates and their volume. `Usb.java` knows what is plugged in, and the driver is
//! `usb_dac.rs`.
//!
//! Nothing here runs by itself: Android tells when something is plugged in or out.

use crate::bridge;
use crate::output::direct::{Book, Host, Plugged, Trouble, Usb, fs};
use crate::output::{DeviceInfo, USB};
use crate::player::Shared;
use jni::objects::{Global, JClass, JString};
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::sys::jint;
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str};
use std::os::fd::{FromRawFd, OwnedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const FILE: &str = "usb.json";

struct Java {
    vm: JavaVM,
    usb: Global<JClass<'static>>,
}

/// The volumes and rates of the DACs, and where they are saved.
#[derive(Default)]
struct Saved {
    book: Book,
    dir: Option<PathBuf>,
    dirty: bool,
}

static JAVA: OnceLock<Java> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static SAVED: Mutex<Option<Saved>> = Mutex::new(None);
/// What is plugged in, until something changes.
static PLUGGED: Mutex<Option<Vec<Plugged>>> = Mutex::new(None);
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// The DAC last asked about by itself, so that each is asked about once.
static ASKED: Mutex<String> = Mutex::new(String::new());
/// What to say on the screen about the volume, and since when.
static NOTE: Mutex<Option<(String, Instant)>> = Mutex::new(None);
/// The volume the lock screen was last told.
static TOLD: AtomicI32 = AtomicI32::new(-1);

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Usb_init<'caller>(
    mut env: EnvUnowned<'caller>,
    class: JClass<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let java = Java {
            vm: env.get_java_vm()?,
            usb: env.new_global_ref(&class)?,
        };
        let _ = JAVA.set(java);
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// A panic must not cross into Java.
fn safe<T: Default>(work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_default()
}

/// Something was plugged in or out, or the question was answered.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Usb_changed<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
) {
    safe(look_again);
}

fn look_again() {
    *lock(&PLUGGED) = None;
    CHANGES.fetch_add(1, SeqCst);
    if let Some(shared) = SHARED.get() {
        // The engine moves to the DAC, or stops because it is gone.
        shared.devices.fetch_add(1, SeqCst);
        shared.wake();
        // The chosen one was plugged in again, and Android forgets the permission each time.
        if watched() {
            ask_for_chosen();
        }
    }
    bridge::repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Usb_steers<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
) -> bool {
    safe(|| steers() || bridge::with_speaker(|_| ()).is_some())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Usb_step<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
    direction: jint,
) -> jint {
    safe(|| {
        let moved = bridge::with_speaker(|player| {
            let now = percent(player.volume());
            let next = match direction {
                0 => 0,
                up if up > 0 => now + 4,
                _ => now - 4,
            };
            player.set_speaker_volume(next.clamp(0, 100) as f32 / 100.0);
            bridge::repaint();
            percent(player.volume())
        });
        if let Some(now) = moved {
            return now;
        }
        let now = percent(volume());
        // One press is 2%: about 2 dB where a new DAC begins, and less above.
        let next = match direction {
            0 => 0,
            up if up > 0 => now + 2,
            _ => now - 2,
        };
        set_volume(next.clamp(0, 100) as f32 / 100.0);
        percent(volume())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Usb_setVolume<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
    volume: jint,
) {
    safe(|| {
        let volume = volume.clamp(0, 100) as f32 / 100.0;
        let moved = bridge::with_speaker(|player| player.set_speaker_volume(volume));
        if moved.is_none() {
            set_volume(volume);
        }
    });
}

/// Runs `work` with the class, on any thread. A failure is logged and gives `other`.
fn java<T>(other: T, work: impl FnOnce(&mut Env, &Global<JClass>) -> jni::errors::Result<T>) -> T {
    let Some(java) = JAVA.get() else {
        return other;
    };
    let done = java.vm.attach_current_thread(|env| work(env, &java.usb));
    done.unwrap_or_else(|e: jni::errors::Error| {
        crate::log::write(&format!("a call to Usb.java failed: {e}"));
        other
    })
}

fn tell(name: &JNIStr, signature: MethodSignature, args: &[JValue]) {
    java((), |env, class| {
        env.call_static_method(class, name, &signature, args)
            .map(drop)
    });
}

/// Calls a method that takes the path of a DAC.
fn with_path<T>(
    other: T,
    path: &str,
    work: impl FnOnce(&mut Env, &Global<JClass>, JValue) -> jni::errors::Result<T>,
) -> T {
    java(other, |env, class| {
        let path = env.new_string(path)?;
        work(env, class, (&path).into())
    })
}

fn watched() -> bool {
    java(false, |env, class| {
        let seen = env.call_static_method(class, jni_str!("watched"), jni_sig!("()Z"), &[]);
        seen?.z()
    })
}

/// What is plugged in, asked of Android only after a change.
fn plugged() -> Vec<Plugged> {
    let mut known = lock(&PLUGGED);
    if known.is_none() && JAVA.get().is_some() {
        let text = java(String::new(), |env, class| {
            let signature = jni_sig!("()Ljava/lang/String;");
            let text = env.call_static_method(class, jni_str!("list"), signature, &[])?;
            let text = env.cast_local::<JString>(text.l()?)?;
            text.try_to_string(env)
        });
        *known = Some(Plugged::read(&text));
    }
    known.clone().unwrap_or_default()
}

fn find(id: &str) -> Option<Plugged> {
    plugged().into_iter().find(|p| p.id == id)
}

/// The DAC chosen as the output, whether it is there or not.
fn chosen() -> Option<String> {
    let id = SHARED.get()?.output_config().0?;
    id.starts_with(USB).then_some(id)
}

/// The USB DACs plugged in that can be driven directly. Cheap, and empty without one.
pub fn list() -> Vec<DeviceInfo> {
    let mut all: Vec<DeviceInfo> = Vec::new();
    for Plugged { id, name, .. } in plugged() {
        // Two of the same are one choice: the first is used.
        if !all.iter().any(|d| d.id == id) {
            all.push(DeviceInfo { id, name });
        }
    }
    all
}

/// Whether the user let the app use this DAC. Never blocks.
pub fn allowed(id: &str) -> bool {
    find(id).is_some_and(|p| p.allowed)
}

/// Shows Android's question. `changes()` grows when it is answered, and when a DAC comes or goes.
pub fn ask(id: &str) {
    if let Some(dac) = find(id) {
        with_path((), &dac.path, |env, class, path| {
            let signature = jni_sig!("(Ljava/lang/String;)V");
            env.call_static_method(class, jni_str!("ask"), signature, &[path])
                .map(drop)
        });
    }
}

pub fn changes() -> u64 {
    CHANGES.load(SeqCst)
}

/// Rates the DAC offers, for the rate list; empty when not known yet: it has to play once.
pub fn rates(id: &str) -> Vec<u32> {
    book(|b| b.book.rates(id))
}

/// The chosen DAC is there, but the app may not use it yet. Asks, once each time it is plugged in.
pub fn ask_for_chosen() -> bool {
    let Some(dac) = chosen().and_then(|id| find(&id)) else {
        return false;
    };
    if dac.allowed {
        return false;
    }
    let first = std::mem::replace(&mut *lock(&ASKED), dac.path.clone()) != dac.path;
    if first {
        ask(&dac.id);
    }
    true
}

/// True while the sound goes to the chosen DAC without Android's mixer, or would when played.
/// Then the volume is [`volume`], and the phone's does nothing.
pub fn steers() -> bool {
    chosen().is_some_and(|id| allowed(&id))
}

/// The volume of the app for the mixer of Android.
fn app_volume() -> f32 {
    SHARED.get().map_or(0.0, |s| s.gain().cbrt() as f32)
}

/// The most the listener lets the volume of this DAC be.
fn limit(id: &str) -> f32 {
    crate::limits::of(&crate::outs::Chosen::dac(id))
}

/// The volume remembered for `id`, under its limit.
fn volume_of(id: &str) -> f32 {
    let app = app_volume();
    book(|b| b.book.volume(id, app)).min(limit(id))
}

/// The position of the volume for the chosen DAC, 0 to 1.
pub fn volume() -> f32 {
    chosen().map_or_else(app_volume, |id| volume_of(&id))
}

/// Never above the limit of the DAC.
pub fn set_volume(volume: f32) {
    let (Some(id), Some(shared)) = (chosen(), SHARED.get()) else {
        return;
    };
    let volume = volume.min(limit(&id));
    book(|b| {
        b.book.set_volume(&id, volume);
        b.dirty = true;
    });
    shared.set_direct_volume(volume);
    let text = format!("Volume do DAC: {}%", percent(volume));
    *lock(&NOTE) = Some((text, Instant::now()));
    bridge::repaint();
}

/// The volume was changed by a key: what to show for a moment.
pub fn take_note() -> Option<String> {
    let (text, at) = lock(&NOTE).take()?;
    // One from while the screen was off is of no use any more.
    (at.elapsed() < Duration::from_secs(2)).then_some(text)
}

fn percent(volume: f32) -> i32 {
    (volume * 100.0).round() as i32
}

fn book<T>(work: impl FnOnce(&mut Saved) -> T) -> T {
    work(lock(&SAVED).get_or_insert_default())
}

/// Reads the volumes of the DACs used before. Called before the player is made.
pub fn start(dir: &Path) {
    let (known, keep) = crate::files::load_at(dir, FILE);
    book(|b| {
        b.book = known;
        // A file that could not be read is left alone.
        b.dir = (!keep).then(|| dir.to_path_buf());
    });
}

/// Whether Java was told that a device of the network plays.
static CASTING: AtomicBool = AtomicBool::new(false);

/// Saves the volumes, if any changed, and tells the lock screen and the keys of the phone which
/// volume they change. Called now and then by the keeper thread.
pub fn keep() {
    let speaker = bridge::with_speaker(|player| percent(player.volume()));
    if CASTING.swap(speaker.is_some(), SeqCst) != speaker.is_some() {
        let on = [JValue::Bool(speaker.is_some())];
        tell(jni_str!("casting"), jni_sig!("(Z)V"), &on);
    }
    let told = speaker.unwrap_or_else(|| if steers() { percent(volume()) } else { -1 });
    if TOLD.swap(told, SeqCst) != told {
        tell(jni_str!("remote"), jni_sig!("(I)V"), &[JValue::Int(told)]);
        // Not while it still moves.
        return;
    }
    let changed = book(|b| {
        let changed = std::mem::take(&mut b.dirty);
        (changed && b.dir.is_some()).then(|| (b.dir.clone(), b.book.clone()))
    });
    if let Some((Some(dir), book)) = changed
        && let Err(e) = crate::store::save(&dir, FILE, &book)
    {
        crate::log::write(&format!("could not save the volume of the DAC: {e}"));
    }
}

/// Called by the engine before it plays.
pub fn follow(shared: Arc<Shared>) {
    let _ = SHARED.set(shared);
}

/// The sound goes from the DAC `id` back to Android's mixer.
pub fn went_back(id: &str) {
    // Unplugged, the sound goes elsewhere, with the volume of that place.
    if find(id).is_none() {
        return;
    }
    let app = book(|b| b.book.volume(id, 0.0)).min(limit(id));
    tell(
        jni_str!("lower"),
        jni_sig!("(I)V"),
        &[JValue::Int(percent(app))],
    );
}

/// What the driver asks of Android.
pub struct Android;

impl Host for Android {
    fn plugged(&self, id: &str) -> Option<Plugged> {
        find(id)
    }

    fn open(&self, id: &str) -> Result<Box<dyn Usb>, Trouble> {
        let dac = find(id).ok_or(Trouble::Gone)?;
        let fd = with_path(-3, &dac.path, |env, class, path| {
            let signature = jni_sig!("(Ljava/lang/String;)I");
            let fd = env.call_static_method(class, jni_str!("open"), signature, &[path]);
            fd?.i()
        });
        match fd {
            0.. => {
                // SAFETY: `Usb.open` made this descriptor for us and no longer knows it.
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                Ok(Box::new(fs::Device::new(fd)))
            }
            -1 => Err(Trouble::Gone),
            -2 => Err(Trouble::NotAllowed),
            _ => Err(Trouble::Failed("o Android não abriu o DAC".into())),
        }
    }

    fn volume(&self, id: &str) -> f32 {
        volume_of(id)
    }

    fn begin(&self, id: &str, raised: bool) -> f32 {
        let app = app_volume();
        book(|b| {
            b.dirty = true;
            b.book.begin(id, app, raised)
        })
        .min(limit(id))
    }

    fn learn(&self, id: &str, rates: Vec<u32>) {
        let new = book(|b| {
            let new = b.book.rates(id) != rates;
            b.book.learn(id, rates);
            b.dirty |= new;
            new
        });
        if new {
            CHANGES.fetch_add(1, SeqCst);
            bridge::repaint();
        }
    }
}
