//! The bridge to the Java part of the app, in `android/java`: the activity, which asks for the
//! permissions and knows the bars of the system, and a foreground service with a media session,
//! which keeps the music going with the screen off and puts its controls on the lock screen and in
//! the notification. It also pauses for calls and when headphones are unplugged.
//!
//! Java calls in through the `Java_app_sixhz_Bridge_*` functions; Rust calls the static methods of
//! `app.sixhz.Bridge`. The keeper thread tells the session what plays and saves the queue and the
//! listens, also while no screen of the app is drawn.

use crate::client::PcFiles;
use crate::codec::{self, Codec};
use crate::downloads::Downloads;
use crate::outs::{self, Out};
use crate::player::Player;
use crate::queue::SavedQueue;
use crate::servers::Servers;
use crate::sleep::Sleep;
use crate::source::Sources;
use eframe::egui::Context;
use jni::objects::{Global, JByteArray, JClass, JIntArray, JObject, JString};
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::sys::{jboolean, jint, jlong};
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

struct Java {
    vm: JavaVM,
    bridge: Global<JClass<'static>>,
}

static JAVA: OnceLock<Java> = OnceLock::new();
static PLAYER: OnceLock<Arc<Player>> = OnceLock::new();
/// The screens of now; none while the app is out of the recent apps.
static SCREEN: Mutex<Option<Context>> = Mutex::new(None);
static FILES: OnceLock<(Sources, PcFiles, Servers, Arc<Downloads>)> = OnceLock::new();
/// The sleep timer, which must not be forgotten with the screens.
static SLEEP: Mutex<Sleep> = Mutex::new(Sleep::new());
/// The keeper stopped the music for the sleep timer, and no screen knows yet.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Goes up with each answer to a permission, so that the app looks for the music again.
static ANSWERS: AtomicU64 = AtomicU64::new(0);
/// Goes up when an output of Android comes or goes.
static OUTPUTS: AtomicU64 = AtomicU64::new(0);
/// The outputs as they were after that many changes.
static KNOWN: Mutex<Option<(u64, Vec<Out>)>> = Mutex::new(None);
/// The most the volume of Android may be now, in percent, as Java was last told.
static MOST: AtomicI32 = AtomicI32::new(100);
/// What Android last said of the codec, and when.
static CODEC: Mutex<Option<(Instant, Codec)>> = Mutex::new(None);
static VISIBLE: AtomicBool = AtomicBool::new(true);
/// Told at once when the app comes on screen or leaves it: no frame is drawn to notice.
static ON_SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
static PROFILE: Mutex<Option<Profile>> = Mutex::new(None);
/// The last answer to [`ask_files`].
static GRANTED: Mutex<Option<(Files, bool)>> = Mutex::new(None);
/// The picture the listener chose for a cover.
static PICTURE: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// The file the listener chose, with its name.
static FILE: Mutex<Option<(String, Vec<u8>)>> = Mutex::new(None);
/// When the sleep timer stops the music, which may be with the screen off.
static STOP_AT: Mutex<Option<Instant>> = Mutex::new(None);

type Shown = Box<dyn Fn(bool) + Send>;

/// The text of an equalizer profile that the listener chose or pasted.
pub struct Profile {
    /// Of the file; empty from the clipboard.
    pub name: String,
    /// None when it could not be read.
    pub text: Option<String>,
}

/// What the session and the notification ask the player to do, as `Bridge.java` numbers them.
const PLAY: jint = 1;
const PAUSE: jint = 2;
const TOGGLE: jint = 3;
const NEXT: jint = 4;
const PREVIOUS: jint = 5;
const SEEK: jint = 6;

/// The permissions the app asks for, as `Bridge.java` numbers them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Permission {
    /// READ_MEDIA_AUDIO, or READ_EXTERNAL_STORAGE before Android 13.
    Music = 0,
    /// POST_NOTIFICATIONS, from Android 13.
    Notifications = 1,
    /// BLUETOOTH_CONNECT, from Android 12.
    Bluetooth = 2,
    /// Every file, from Android 11: without it CUE and ISO files cannot be seen.
    Files = 3,
}

/// The shared folders where Android keeps music and downloads, on the phone and on a memory card.
pub fn music_folders() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/storage/emulated/0")];
    if let Ok(cards) = std::fs::read_dir("/storage") {
        for card in cards.flatten() {
            let name = card.file_name();
            if name != "emulated" && name != "self" {
                roots.push(card.path());
            }
        }
    }
    let inside = |root: &PathBuf| ["Music", "Download"].map(|f| root.join(f));
    let all = roots.iter().flat_map(inside);
    all.filter(|f| f.is_dir()).collect()
}

/// What the app asks to do with files of the listener, as `Files.java` numbers them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Files {
    Write = 61,
    Trash = 62,
}

/// Called by `MainActivity` before anything else.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_nativeInit<'caller>(
    mut env: EnvUnowned<'caller>,
    class: JClass<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let java = Java {
            vm: env.get_java_vm()?,
            bridge: env.new_global_ref(&class)?,
        };
        let _ = JAVA.set(java);
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// A button of the notification, the lock screen, headphones or a car, or the loss of the sound to
/// a call or another app.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_command<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
    code: jint,
    at: jlong,
) {
    when_begun(move |player| match code {
        PLAY if !player.is_playing() => player.toggle(),
        PAUSE => player.pause(),
        TOGGLE => player.toggle(),
        NEXT => player.next(),
        PREVIOUS => player.previous(),
        SEEK => player.seek(at.max(0) as f64 / 1000.0),
        _ => {}
    });
}

type Order = Box<dyn FnOnce(&Player) + Send>;

/// The orders that came before the player was ready for them; none once it is.
static WAITING: Mutex<Option<Vec<Order>>> = Mutex::new(Some(Vec::new()));

/// Gives the player an order, as soon as every setting of the listener was applied to it.
fn when_begun(order: impl FnOnce(&Player) + Send + 'static) {
    let mut waiting = lock(&WAITING);
    if let Some(all) = &mut *waiting {
        all.push(Box::new(order));
        return;
    }
    drop(waiting);
    obey(Box::new(order));
}

fn obey(order: Order) {
    if let Some(player) = PLAYER.get() {
        // A panic must not cross into Java.
        let _ = catch_unwind(AssertUnwindSafe(|| order(player)));
        repaint();
    }
}

/// The player is as the listener left it: what waited for it happens now.
pub fn begun() {
    let waited = lock(&WAITING).take();
    waited.into_iter().flatten().for_each(obey);
}

/// The service began without screens, for a widget, headphones or a car.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_begin<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    dir: JString<'caller>,
) {
    let dir = env
        .with_env(|env| dir.try_to_string(env))
        .resolve::<jni::errors::LogErrorAndDefault>();
    if !dir.is_empty() {
        let _ = catch_unwind(|| crate::behind::start(dir.into()));
    }
}

/// The rows in `id` for a car, five texts each: what it is called here, its title, the line under
/// it, the track with its cover and whether it opens. Waits for the library.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_children<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    id: JString<'caller>,
) -> JObject<'caller> {
    env.with_env(|env| -> jni::errors::Result<JObject> {
        let id = id.try_to_string(env)?;
        let rows = catch_unwind(|| crate::car::ready().children(&id)).unwrap_or_default();
        let all: Vec<String> = (rows.into_iter())
            .flat_map(|r| {
                let cover = r.cover.map_or_else(String::new, |c| c.as_str().to_string());
                let opens = if r.opens { "1" } else { "" };
                [r.id, r.title, r.detail, cover, opens.to_string()]
            })
            .collect();
        texts(env, all.into_iter())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}

/// Plays the row `id` of a car, or with `spoken` the music with that name.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_playRow<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    id: JString<'caller>,
    spoken: jboolean,
) {
    let id = env
        .with_env(|env| id.try_to_string(env))
        .resolve::<jni::errors::LogErrorAndDefault>();
    std::thread::spawn(move || {
        let shelves = crate::car::ready();
        let found = if spoken {
            shelves.asked(&id)
        } else {
            shelves.plays(&id)
        };
        if let Some(found) = found {
            when_begun(move |player| {
                let start = match found.shuffled {
                    true => crate::app::any_of(found.tracks.len()),
                    false => found.start,
                };
                player.set_shuffle(found.shuffled);
                player.play(found.tracks, start);
            });
        }
    });
}

/// The cover of a track of the library, as a JPEG; empty without one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_coverOf<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    id: JString<'caller>,
) -> JObject<'caller> {
    env.with_env(|env| -> jni::errors::Result<JObject> {
        let id = crate::source::TrackId::new(id.try_to_string(env)?);
        let cover = catch_unwind(|| {
            let shelves = crate::car::ready();
            small_cover(&FILES.get()?.0, shelves.lib.track(&id)?, 320)
        });
        let cover = cover.ok().flatten().unwrap_or_default();
        Ok(env.byte_array_from_slice(&cover)?.into())
    })
    .resolve::<jni::errors::LogErrorAndDefault>()
}

/// The player goes on without screens.
pub fn has_player() -> bool {
    PLAYER.get().is_some()
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

/// Draws the screen again, from any thread.
pub fn repaint() {
    let screen = lock(&SCREEN).clone();
    if let Some(ctx) = screen {
        ctx.request_repaint();
    }
}

/// The listener answered a permission request.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_answered<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
) {
    ANSWERS.fetch_add(1, SeqCst);
    repaint();
}

/// An output of Android came or went.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_outputsChanged<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
) {
    OUTPUTS.fetch_add(1, SeqCst);
    if let Some(player) = PLAYER.get() {
        player.devices_changed();
    }
    repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_shown<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
    visible: jboolean,
) {
    VISIBLE.store(visible, SeqCst);
    if let Some(tell) = &*ON_SHOWN.lock().unwrap_or_else(|e| e.into_inner()) {
        let _ = catch_unwind(AssertUnwindSafe(|| tell(visible)));
    }
    repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_profile<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    name: JString<'caller>,
    text: JString<'caller>,
) {
    let profile = env
        .with_env(|env| -> jni::errors::Result<Option<Profile>> {
            let text = if text.is_null() {
                None
            } else {
                Some(text.try_to_string(env)?)
            };
            let name = name.try_to_string(env)?;
            Ok(Some(Profile { name, text }))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = profile;
    repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_granted<'caller>(
    _: EnvUnowned<'caller>,
    _: JClass<'caller>,
    what: jint,
    yes: jboolean,
) {
    let what = match what {
        62 => Files::Trash,
        _ => Files::Write,
    };
    *lock(&GRANTED) = Some((what, yes));
    repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_picture<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    image: JByteArray<'caller>,
) {
    let image = env
        .with_env(|env| env.convert_byte_array(&image))
        .resolve::<jni::errors::LogErrorAndDefault>();
    *lock(&PICTURE) = Some(image);
    repaint();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sixhz_Bridge_file<'caller>(
    mut env: EnvUnowned<'caller>,
    _: JClass<'caller>,
    name: JString<'caller>,
    bytes: JByteArray<'caller>,
) {
    let file = env
        .with_env(|env| -> jni::errors::Result<_> {
            Ok((name.try_to_string(env)?, env.convert_byte_array(&bytes)?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    *lock(&FILE) = Some(file);
    repaint();
}

/// Runs `work` with the bridge class, on any thread. Its local references go with it.
fn java<T: Default>(work: impl FnOnce(&mut Env, &Global<JClass>) -> jni::errors::Result<T>) -> T {
    let Some(java) = JAVA.get() else {
        return T::default();
    };
    let done = java.vm.attach_current_thread(|env| work(env, &java.bridge));
    done.unwrap_or_default()
}

/// A static method of `Bridge` that returns nothing.
fn tell(name: &JNIStr, signature: MethodSignature, args: &[JValue]) {
    java(|env, class| {
        env.call_static_method(class, name, &signature, args)
            .map(drop)
    });
}

pub fn has(permission: Permission) -> bool {
    java(|env, class| {
        let args = [JValue::Int(permission as jint)];
        let has = env.call_static_method(class, jni_str!("has"), jni_sig!("(I)Z"), &args);
        has?.z()
    })
}

pub fn ask(permission: Permission) {
    let args = [JValue::Int(permission as jint)];
    tell(jni_str!("ask"), jni_sig!("(I)V"), &args);
}

/// Changes with each answer to [`ask`].
pub fn answers() -> u64 {
    ANSWERS.load(SeqCst)
}

/// The Android version, as its API level.
pub fn sdk() -> i32 {
    java(|env, class| {
        let sdk = env.call_static_method(class, jni_str!("sdk"), jni_sig!("()I"), &[]);
        sdk?.i()
    })
}

/// The keyboard of the system, for the search.
pub fn keyboard(show: bool) {
    let args = [JValue::Bool(show)];
    tell(jni_str!("keyboard"), jni_sig!("(Z)V"), &args);
}

/// How much larger than usual the listener wants the text of Android.
pub fn font_scale() -> f32 {
    let scale = java(|env, class| {
        let scale = env.call_static_method(class, jni_str!("fontScale"), jni_sig!("()F"), &[]);
        scale?.f()
    });
    if scale > 0.0 { scale } else { 1.0 }
}

/// The outputs of Android now. Asks Android each time: see [`output_changes`].
pub fn outputs() -> Vec<Out> {
    let list = java(|env, class| {
        let signature = jni_sig!("()Ljava/lang/String;");
        let list = env.call_static_method(class, jni_str!("outputs"), signature, &[]);
        JString::cast_local(env, list?.l()?)?.try_to_string(env)
    });
    outs::read(&list)
}

/// Changes when an output comes or goes.
pub fn output_changes() -> u64 {
    OUTPUTS.load(SeqCst)
}

/// The rate of the mixer of Android, when it says.
pub fn mixer_rate() -> Option<u32> {
    let rate = java(|env, class| {
        let rate = env.call_static_method(class, jni_str!("mixerRate"), jni_sig!("()I"), &[]);
        rate?.i()
    });
    u32::try_from(rate).ok().filter(|r| *r > 0)
}

/// The number of the output that Android sends the music to, 0 when it does not say.
pub fn routed() -> i32 {
    crate::output::routed()
}

/// The output that the music goes to changed.
pub fn rerouted() {
    hold_volume();
    repaint();
}

/// Holds the volume of Android under the limit of the output that plays, and only while it plays.
/// A DAC played to without Android has a volume of its own, limited in `usb.rs`.
pub fn hold_volume() {
    let playing = (PLAYER.get()).filter(|p| p.is_playing() && p.casting().is_none());
    let most = if let Some(player) = playing {
        let changes = output_changes();
        let mut known = lock(&KNOWN);
        if known.as_ref().is_none_or(|k| k.0 != changes) {
            *known = Some((changes, outputs()));
        }
        let outs = known.as_ref().map_or(&[][..], |k| &k.1);
        let out = outs::real(outs, routed()).map(outs::Out::chosen);
        let dac = player
            .output()
            .0
            .filter(|id| id.starts_with(crate::output::USB));
        if let Some(out) = dac.map(|id| outs::Chosen::dac(&id)).or(out.clone()) {
            player.heard_on(&out.key());
        }
        if player.shaping().loudness.on {
            player.set_system_volume(system_volume());
        }
        out.map_or(1.0, |out| crate::limits::of(&out))
    } else {
        1.0
    };
    let percent = (most * 100.0).round() as i32;
    if MOST.swap(percent, SeqCst) != percent {
        let args = [JValue::Int(percent)];
        tell(jni_str!("limit"), jni_sig!("(I)V"), &args);
    }
}

/// The position of the music volume of Android, from 0 to 1.
fn system_volume() -> f32 {
    let position = java(|env, class| {
        let position = env.call_static_method(class, jni_str!("volume"), jni_sig!("()F"), &[]);
        position?.f()
    });
    if position > 0.0 { position } else { 1.0 }
}

/// The codec of the Bluetooth headphones, asked of Android once a second at most.
pub fn codec() -> Codec {
    let mut last = lock(&CODEC);
    if let Some((at, codec)) = &*last
        && at.elapsed() < Duration::from_secs(1)
    {
        return codec.clone();
    }
    let text = java(|env, class| {
        let signature = jni_sig!("()Ljava/lang/String;");
        let text = env.call_static_method(class, jni_str!("codec"), signature, &[]);
        JString::cast_local(env, text?.l()?)?.try_to_string(env)
    });
    let codec = codec::read(&text);
    *last = Some((Instant::now(), codec.clone()));
    codec
}

/// Android asks the listener whether the app may be linked to the headphones.
pub fn link_codec() {
    tell(jni_str!("linkCodec"), jni_sig!("()V"), &[]);
}

/// Opens the document picker of Android. What is chosen comes through [`take_profile`].
pub fn choose_profile() {
    tell(jni_str!("chooseProfile"), jni_sig!("()V"), &[]);
}

/// Reads the clipboard, also into [`take_profile`].
pub fn paste_profile() {
    tell(jni_str!("pasteProfile"), jni_sig!("()V"), &[]);
}

pub fn take_profile() -> Option<Profile> {
    PROFILE.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Android asks the listener whether the app may do this with the files. The answer comes through
/// [`take_grant`].
pub fn ask_files(what: Files, paths: &[PathBuf]) {
    *lock(&GRANTED) = None;
    java(|env, class| {
        let list = texts(env, paths.iter().map(|p| p.to_string_lossy()))?;
        let args = [JValue::Int(what as jint), (&list).into()];
        let signature = jni_sig!("(I[Ljava/lang/String;)V");
        env.call_static_method(class, jni_str!("askFiles"), signature, &args)
            .map(drop)
    });
}

pub fn take_grant(what: Files) -> Option<bool> {
    lock(&GRANTED).take_if(|g| g.0 == what).map(|g| g.1)
}

/// Writes the file `from` over the music file `path`, which [`ask_files`] was granted for.
pub fn put_file(path: &Path, from: &Path) -> bool {
    java(|env, class| {
        let path = env.new_string(path.to_string_lossy())?;
        let from = env.new_string(from.to_string_lossy())?;
        let signature = jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z");
        let args = [(&path).into(), (&from).into()];
        let done = env.call_static_method(class, jni_str!("putFile"), signature, &args);
        done?.z()
    })
}

/// Opens the gallery of Android. What is chosen comes through [`take_picture`].
pub fn choose_picture() {
    tell(jni_str!("choosePicture"), jni_sig!("()V"), &[]);
}

/// Lets the listener choose any file, which comes through [`take_file`].
pub fn choose_file() {
    tell(jni_str!("chooseFile"), jni_sig!("()V"), &[]);
}

/// The name and the bytes of the file, which are empty when it could not be read.
pub fn take_file() -> Option<(String, Vec<u8>)> {
    lock(&FILE).take()
}

/// A JPEG or a PNG, empty when it could not be read.
pub fn take_picture() -> Option<Vec<u8>> {
    lock(&PICTURE).take()
}

fn texts<'a, T: AsRef<str>>(
    env: &mut Env<'a>,
    list: impl ExactSizeIterator<Item = T>,
) -> jni::errors::Result<JObject<'a>> {
    let empty = env.new_string("")?;
    let array = env.new_object_array(list.len() as jint, jni_str!("java/lang/String"), &empty)?;
    for (i, text) in list.enumerate() {
        let text = env.new_string(text.as_ref())?;
        array.set_element(env, i, &text)?;
    }
    Ok(array.into())
}

/// A request to the internet, over the TLS of Android: the status and the answer. Blocks, so never
/// on the thread of the screens.
pub fn http(
    method: &str,
    address: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    seconds: i32,
) -> Option<(u16, Vec<u8>)> {
    let mut answer = java(|env, class| {
        let method = env.new_string(method)?;
        let address = env.new_string(address)?;
        let pairs: Vec<&str> = headers.iter().flat_map(|h| [h.0, h.1]).collect();
        let headers = texts(env, pairs.into_iter())?;
        let body: JObject = match body {
            Some(bytes) => env.byte_array_from_slice(bytes)?.into(),
            None => JObject::null(),
        };
        let args = [
            (&method).into(),
            (&address).into(),
            (&headers).into(),
            (&body).into(),
            JValue::Int(seconds),
        ];
        let signature = jni_sig!("(Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;[BI)[B");
        let answer = env.call_static_method(class, jni_str!("http"), signature, &args);
        let answer = answer?.l()?;
        if answer.is_null() {
            return Ok(Vec::new());
        }
        let answer = JByteArray::cast_local(env, answer)?;
        env.convert_byte_array(&answer)
    });
    if answer.len() < 4 {
        return None;
    }
    let status = u16::from_be_bytes([answer[2], answer[3]]);
    Some((status, answer.split_off(4)))
}

/// Opens a connection to a speaker: its number, and the address of the phone in it. See `Tls.java`.
pub fn tls_open(host: &str, port: u16) -> Option<(i32, String)> {
    let text = java(|env, class| {
        let host = env.new_string(host)?;
        let args = [(&host).into(), JValue::Int(port.into())];
        let signature = jni_sig!("(Ljava/lang/String;I)Ljava/lang/String;");
        let text = env.call_static_method(class, jni_str!("tlsOpen"), signature, &args);
        JString::cast_local(env, text?.l()?)?.try_to_string(env)
    });
    let (id, local) = text.split_once(' ')?;
    Some((id.parse().ok()?, local.into()))
}

/// A 1, then what the speaker said, which may be nothing yet; anything else once it is gone.
pub fn tls_read(id: i32) -> Vec<u8> {
    java(|env, class| {
        let args = [JValue::Int(id)];
        let bytes = env.call_static_method(class, jni_str!("tlsRead"), jni_sig!("(I)[B"), &args);
        let bytes = JByteArray::cast_local(env, bytes?.l()?)?;
        env.convert_byte_array(&bytes)
    })
}

pub fn tls_write(id: i32, bytes: &[u8]) -> bool {
    java(|env, class| {
        let bytes = env.byte_array_from_slice(bytes)?;
        let args = [JValue::Int(id), (&bytes).into()];
        env.call_static_method(class, jni_str!("tlsWrite"), jni_sig!("(I[B)Z"), &args)?
            .z()
    })
}

pub fn tls_close(id: i32) {
    tell(jni_str!("tlsClose"), jni_sig!("(I)V"), &[JValue::Int(id)]);
}

/// What `vault.rs` kept with a name.
pub fn secret(name: &str) -> Option<String> {
    let text = java(|env, class| {
        let name = env.new_string(name)?;
        let signature = jni_sig!("(Ljava/lang/String;)Ljava/lang/String;");
        let text = env.call_static_method(class, jni_str!("secret"), signature, &[(&name).into()]);
        JString::cast_local(env, text?.l()?)?.try_to_string(env)
    });
    // A mark before it tells an empty one from none.
    text.strip_prefix('=').map(String::from)
}

fn keep_or_forget(name: &str, text: Option<&str>) -> bool {
    java(|env, class| {
        let name = env.new_string(name)?;
        let text: JObject = match text {
            Some(text) => env.new_string(format!("={text}"))?.into(),
            None => JObject::null(),
        };
        let args = [(&name).into(), (&text).into()];
        let signature = jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z");
        env.call_static_method(class, jni_str!("keepSecret"), signature, &args)?
            .z()
    })
}

pub fn keep_secret(name: &str, text: &str) -> bool {
    keep_or_forget(name, Some(text))
}

pub fn forget_secret(name: &str) -> bool {
    keep_or_forget(name, None)
}

/// Calls `tell` when the app comes on screen or leaves it, and once now. Replaces the one before.
pub fn on_shown(tell: impl Fn(bool) + Send + 'static) {
    tell(VISIBLE.load(SeqCst));
    *ON_SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(tell));
}

/// Dark icons on the bars of the system for a light theme.
pub fn bars(light: bool) {
    let args = [JValue::Bool(light)];
    tell(jni_str!("bars"), jni_sig!("(Z)V"), &args);
}

/// What the bars of the system, the camera and the keyboard cover at the left, top, right and
/// bottom, in pixels.
pub fn insets() -> [i32; 4] {
    java(|env, class| {
        let got = env.call_static_method(class, jni_str!("insets"), jni_sig!("()[I"), &[]);
        let array = JIntArray::cast_local(env, got?.l()?)?;
        let mut out = [0; 4];
        array.get_region(env, 0, &mut out)?;
        Ok(out)
    })
}

/// A method of `Bridge` that gives a text, None when it is empty.
fn text_of(name: &JNIStr) -> Option<String> {
    let text = java(|env, class| {
        let signature = jni_sig!("()Ljava/lang/String;");
        let text = env.call_static_method(class, name, signature, &[]);
        JString::cast_local(env, text?.l()?)?.try_to_string(env)
    });
    (!text.is_empty()).then_some(text)
}

/// The text that was copied. Android tells the listener that it was read: only on their tap.
pub fn clipboard() -> Option<String> {
    text_of(jni_str!("clipboard"))
}

/// The address of the phone in its Wi-Fi, or in the one that it makes for others.
pub fn wifi_address() -> Option<String> {
    text_of(jni_str!("wifiAddress"))
}

/// Opens a page in the browser.
pub fn open_url(address: &str) {
    java(|env, class| {
        let address = env.new_string(address)?;
        let signature = jni_sig!("(Ljava/lang/String;)V");
        env.call_static_method(class, jni_str!("openUrl"), signature, &[(&address).into()])
            .map(drop)
    });
}

/// Lets the listener choose an app for a picture, a PNG.
pub fn share(png: &[u8]) {
    java(|env, class| {
        let png: JObject = env.byte_array_from_slice(png)?.into();
        let args = [(&png).into()];
        env.call_static_method(class, jni_str!("share"), jni_sig!("([B)V"), &args)
            .map(drop)
    });
}

/// The folder of the app on the shared storage, which needs no permission.
pub fn own_folder() -> Option<PathBuf> {
    let path = java(|env, class| {
        let signature = jni_sig!("()Ljava/lang/String;");
        let path = env.call_static_method(class, jni_str!("ownFolder"), signature, &[]);
        JString::cast_local(env, path?.l()?)?.try_to_string(env)
    });
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Shows how far the copies of music of the PC are, and keeps the app running meanwhile: the title
/// of the one being copied, how many were, and of how many. None when there are no more.
pub fn downloading(now: Option<(&str, usize, usize)>) {
    working(0, now);
}

/// The same for files that are converted.
pub fn converting(now: Option<(&str, usize, usize)>) {
    working(1, now);
}

/// `what` is how `DownloadService.java` numbers the two.
fn working(what: jint, now: Option<(&str, usize, usize)>) {
    java(|env, class| {
        let title: JObject = match now {
            Some((title, ..)) => env.new_string(title)?.into(),
            None => JObject::null(),
        };
        let (done, all) = now.map_or((0, 0), |n| (n.1 as jint, n.2 as jint));
        let (what, done) = (JValue::Int(what), JValue::Int(done));
        let args = [what, (&title).into(), done, JValue::Int(all)];
        let signature = jni_sig!("(ILjava/lang/String;II)V");
        env.call_static_method(class, jni_str!("downloading"), signature, &args)
            .map(drop)
    });
}

/// Goes to the home screen, as the back button does on the first screen of an app.
pub fn home() {
    tell(jni_str!("home"), jni_sig!("()V"), &[]);
}

/// The sleep timer stops the music at `at`, or never.
pub fn stop_at(at: Option<Instant>) {
    *STOP_AT.lock().unwrap_or_else(|e| e.into_inner()) = at;
}

/// The bytes that are left for the app on the disk with this folder, or with the nearest one above
/// it that exists.
pub fn free_space(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let there = folder.ancestors().find(|f| f.is_dir())?;
    let name = std::ffi::CString::new(there.as_os_str().as_bytes()).ok()?;
    // SAFETY: the name ends with a zero, and the answer is only read when it was written.
    let answer = unsafe {
        let mut answer: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(name.as_ptr(), &mut answer) == 0).then_some(answer)
    }?;
    Some(answer.f_bavail.saturating_mul(answer.f_frsize))
}

/// What the session last showed.
#[derive(Clone, Copy, PartialEq)]
struct Told {
    uid: u64,
    playing: bool,
    /// Where it was, and when.
    position: f64,
    pace: f64,
    at: Instant,
}

impl Told {
    /// The session moves the position on by itself: it is told again only after a jump.
    fn still(&self, uid: u64, playing: bool, position: f64) -> bool {
        let moved = if self.playing {
            self.at.elapsed().as_secs_f64() * self.pace
        } else {
            0.0
        };
        let drift = (self.position + moved - position).abs();
        self.uid == uid && self.playing == playing && drift < 2.0
    }
}

/// What goes on without the screens, for those that come later in the same process.
pub struct Kept {
    pub player: Arc<Player>,
    pub sources: Sources,
    pub pc_files: PcFiles,
    pub servers: Servers,
    pub downloads: Arc<Downloads>,
    pub sleep: Sleep,
}

/// None on the first screens of the process.
pub fn kept(ctx: &Context) -> Option<Kept> {
    let (sources, pc_files, servers, downloads) = FILES.get()?.clone();
    let player = PLAYER.get()?.clone();
    *lock(&SCREEN) = Some(ctx.clone());
    Some(Kept {
        player,
        sources,
        pc_files,
        servers,
        downloads,
        sleep: *lock(&SLEEP),
    })
}

/// The screens close, and leave the sleep timer to the next ones.
pub fn leave(sleep: Sleep) {
    *lock(&SLEEP) = sleep;
}

/// The activity was destroyed: nothing is drawn until the next one.
pub fn screens_gone() {
    *lock(&SCREEN) = None;
    *lock(&ON_SHOWN) = None;
}

/// True once after the keeper stopped the music for the sleep timer.
pub fn take_stopped() -> bool {
    STOPPED.swap(false, SeqCst)
}

/// Starts the keeper thread, once. `saved` is the queue as it is on disk.
pub fn keep(
    player: Arc<Player>,
    (sources, pc_files, servers, downloads): (Sources, PcFiles, Servers, Arc<Downloads>),
    dir: PathBuf,
    saved: SavedQueue,
    ctx: &Context,
) {
    *lock(&SCREEN) = Some(ctx.clone());
    let _ = FILES.set((sources.clone(), pc_files, servers, downloads));
    if PLAYER.set(player.clone()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("keeper".into())
        .spawn(move || Keeper::new(player, sources, dir, saved).run());
}

static KEEPER: OnceLock<std::thread::Thread> = OnceLock::new();
/// What the listener must be told about the speaker, until the screens take it.
static WORD: Mutex<Option<String>> = Mutex::new(None);

/// The keeper looks at the player now.
pub fn wake_keeper() {
    if let Some(keeper) = KEEPER.get() {
        keeper.unpark();
    }
}

pub fn take_word() -> Option<String> {
    lock(&WORD).take()
}

/// What plays on a speaker of the network, for the keys of the volume.
pub fn with_speaker<T>(work: impl FnOnce(&Player) -> T) -> Option<T> {
    let player = PLAYER.get()?;
    player.casting().is_some().then(|| work(player))
}

struct Keeper {
    player: Arc<Player>,
    sources: Sources,
    dir: PathBuf,
    shown: Option<Told>,
    saved: SavedQueue,
    /// The queue on disk could not be put back yet, as when the library was not there: it is
    /// kept until the player has a queue of its own.
    held: bool,
    saved_at: Instant,
    was_playing: bool,
    listens: Vec<crate::listens::Listen>,
}

impl Keeper {
    fn new(player: Arc<Player>, sources: Sources, dir: PathBuf, saved: SavedQueue) -> Keeper {
        Keeper {
            held: player.entries().is_empty() && !saved.tracks.is_empty(),
            player,
            sources,
            dir,
            shown: None,
            saved,
            saved_at: Instant::now(),
            was_playing: false,
            listens: Vec::new(),
        }
    }

    fn run(mut self) {
        let _ = KEEPER.set(std::thread::current());
        loop {
            // Sooner when a speaker said something, as that a track ended.
            std::thread::park_timeout(Duration::from_millis(500));
            if let Some(text) = self.player.update_cast() {
                *lock(&WORD) = Some(text);
                repaint();
            }
            self.sleep_timer();
            self.tell_session();
            crate::social::follow(&self.player);
            crate::usb::keep();
            hold_volume();
            let playing = self.player.is_playing();
            if playing != self.was_playing || self.saved_at.elapsed() > Duration::from_secs(15) {
                self.was_playing = playing;
                self.save();
            }
        }
    }

    fn sleep_timer(&self) {
        let mut stop = STOP_AT.lock().unwrap_or_else(|e| e.into_inner());
        if stop.is_some_and(|t| Instant::now() >= t) {
            *stop = None;
            self.player.pause();
            STOPPED.store(true, SeqCst);
        }
    }

    fn tell_session(&mut self) {
        let Some(entry) = self.player.current() else {
            if self.shown.take().is_some() {
                tell(jni_str!("hide"), jni_sig!("()V"), &[]);
            }
            return;
        };
        let (playing, position) = (self.player.is_playing(), self.player.position());
        let pace = self.player.pace();
        if (self.shown).is_some_and(|s| s.pace == pace && s.still(entry.uid, playing, position)) {
            return;
        }
        let new_track = self.shown.is_none_or(|s| s.uid != entry.uid);
        let cover = new_track
            .then(|| small_cover(&self.sources, &entry.track, 512))
            .flatten();
        let t = &entry.track;
        let millis = |s: f64| (s.max(0.0) * 1000.0) as jlong;
        java(|env, class| {
            let title = env.new_string(&t.title)?;
            let artist = env.new_string(&t.artist)?;
            let album = env.new_string(&t.album)?;
            let image: JObject = match &cover {
                Some(bytes) => env.byte_array_from_slice(bytes)?.into(),
                None => JObject::null(),
            };
            let args = [
                JValue::Long(entry.uid as jlong),
                (&title).into(),
                (&artist).into(),
                (&album).into(),
                JValue::Long(millis(t.seconds)),
                JValue::Long(millis(position)),
                JValue::Float(if playing { pace as f32 } else { 0.0 }),
                (&image).into(),
            ];
            let signature =
                jni_sig!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;JJF[B)V");
            env.call_static_method(class, jni_str!("show"), signature, &args)
                .map(drop)
        });
        self.shown = Some(Told {
            uid: entry.uid,
            playing,
            position,
            pace,
            at: Instant::now(),
        });
    }

    /// The queue and the listens, which the screens may not be there to save.
    fn save(&mut self) {
        self.saved_at = Instant::now();
        let new = self.player.take_listens();
        crate::social::heard(&new);
        self.listens.extend(new);
        if !self.listens.is_empty() && crate::files::add_listens(&self.dir, &self.listens).is_ok() {
            self.listens.clear();
        }
        if !self.player.entries().is_empty() {
            self.held = false;
        }
        let queue = self.player.save();
        if self.held || queue == self.saved {
            return;
        }
        match crate::store::save_queue(&self.dir, &queue, &self.saved) {
            Ok(()) => self.saved = queue,
            Err(e) => crate::log::write(&format!("could not save the queue: {e}")),
        }
    }
}

/// The cover for the lock screen, as a JPEG of at most `side` pixels a side.
fn small_cover(sources: &Sources, track: &crate::library::Track, side: u32) -> Option<Vec<u8>> {
    let raw = sources.cover(&track.id)?;
    let image = image::load_from_memory(&raw)
        .ok()?
        .thumbnail(side, side)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&image)
        .ok()?;
    Some(out)
}
