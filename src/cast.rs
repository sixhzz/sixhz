//! Plays on another device of the local network, from the PC and from the phone: a Google Cast
//! speaker, such as a Google Home or a Nest, a DLNA one (`dlna.rs`) or an AirPlay one
//! (`airplay.rs`).
//!
//! Cast speakers are found with mDNS and controlled with the Cast protocol: messages in a small
//! protobuf envelope over TLS, port 8009. The speaker fetches the music itself from
//! [`crate::cast_media`]. A thread of its own talks to the speaker; [`Cast`] is the side the player
//! holds.

use crate::cast_media::{MediaServer, SPEAKER};
use crate::library::Track;
use crate::{airplay, dlna, lan};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SERVICE: &str = "_googlecast._tcp.local";
/// AirPlay speakers, which give their name after an `@`.
const AIRPLAY: &str = "_raop._tcp.local";
const MDNS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
/// The Default Media Receiver, which every Cast device has.
const APP: &str = "CC1AD845";
const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const MEDIA: &str = "urn:x-cast:com.google.cast.media";
const SENDER: &str = "sender-0";
const PLATFORM: &str = "receiver-0";
const MAX_MESSAGE: usize = 64 * 1024;
/// How often the thread looks at its orders while it waits for the speaker.
pub const POLL: Duration = Duration::from_millis(100);
const PING: Duration = Duration::from_secs(5);
/// Without a word from the speaker in this long, it is gone.
const SILENCE: Duration = Duration::from_secs(20);
const SEARCH: Duration = Duration::from_secs(2);
/// While the settings are open, speakers are looked for again this often.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A CastMessage, with only the fields a sender needs; the payload is always JSON text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub source: String,
    pub destination: String,
    pub namespace: String,
    pub payload: String,
}

impl Message {
    fn new(destination: &str, namespace: &str, payload: &Value) -> Message {
        Message {
            source: SENDER.into(),
            destination: destination.into(),
            namespace: namespace.into(),
            payload: payload.to_string(),
        }
    }

    /// As it goes on the wire: the length, then the protobuf.
    pub fn encode(&self) -> Vec<u8> {
        // protocol_version 0, which is CASTV2_1_0.
        let mut body = vec![1 << 3, 0];
        put_field(&mut body, 2, self.source.as_bytes());
        put_field(&mut body, 3, self.destination.as_bytes());
        put_field(&mut body, 4, self.namespace.as_bytes());
        // payload_type 0, which is STRING.
        body.extend([5 << 3, 0]);
        put_field(&mut body, 6, self.payload.as_bytes());
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend(body);
        out
    }

    /// Reads a protobuf body, skipping the fields it does not know.
    pub fn decode(body: &[u8]) -> Option<Message> {
        let mut m = Message::default();
        let mut at = 0;
        while at < body.len() {
            let (key, next) = varint(body, at)?;
            at = next;
            match key & 7 {
                0 => at = varint(body, at)?.1,
                1 => at += 8,
                5 => at += 4,
                2 => {
                    let (length, next) = varint(body, at)?;
                    let end = next.checked_add(usize::try_from(length).ok()?)?;
                    let text = String::from_utf8_lossy(body.get(next..end)?).into_owned();
                    match key >> 3 {
                        2 => m.source = text,
                        3 => m.destination = text,
                        4 => m.namespace = text,
                        6 => m.payload = text,
                        _ => {}
                    }
                    at = end;
                }
                _ => return None,
            }
        }
        (at == body.len()).then_some(m)
    }
}

fn put_field(out: &mut Vec<u8>, number: u8, bytes: &[u8]) {
    out.push(number << 3 | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn varint(bytes: &[u8], mut at: usize) -> Option<(u64, usize)> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let b = *bytes.get(at)?;
        at += 1;
        value |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Some((value, at));
        }
    }
    None
}

/// Takes the first whole message out of `buffer`. `Err` when the speaker sent nonsense.
fn take_message(buffer: &mut Vec<u8>) -> Result<Option<Message>, String> {
    let Some(&[a, b, c, d]) = buffer.get(..4) else {
        return Ok(None);
    };
    let length = u32::from_be_bytes([a, b, c, d]) as usize;
    if length > MAX_MESSAGE {
        return Err("a message too long".into());
    }
    if buffer.len() < 4 + length {
        return Ok(None);
    }
    let message = Message::decode(&buffer[4..4 + length]).ok_or("a broken message")?;
    buffer.drain(..4 + length);
    Ok(Some(message))
}

/// A speaker, or a group of them, found on the network.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub model: String,
    pub address: SocketAddr,
    pub way: Way,
}

/// How a device is played on.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    Cast,
    Dlna(dlna::Services),
    AirPlay(airplay::Wants),
    /// The browser of the remote control, which plays the music itself, rather than a speaker.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    Browser,
}

impl Way {
    pub fn name(&self) -> &'static str {
        match self {
            Way::Cast => "Chromecast",
            Way::Dlna(_) => "DLNA",
            Way::AirPlay(_) => "AirPlay",
            Way::Browser => "",
        }
    }
}

impl Device {
    pub fn is_browser(&self) -> bool {
        self.way == Way::Browser
    }

    /// What tells it from the others in a list, besides the name.
    pub fn about(&self) -> String {
        match self.model.as_str() {
            "" => self.way.name().into(),
            model => format!("{}, {model}", self.way.name()),
        }
    }
}

/// An mDNS question for every device with a service.
fn query(service: &str) -> Vec<u8> {
    let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in service.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    // PTR, in the Internet class, with the answer asked for straight back.
    q.extend([0, 0, 12, 0x80, 1]);
    q
}

/// A name, following the pointers that shorten it, and where the record goes on after it.
fn read_name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut after = None;
    for _ in 0..64 {
        let length = *packet.get(at)? as usize;
        if length == 0 {
            return Some((labels.join("."), after.unwrap_or(at + 1)));
        }
        if length & 0xc0 == 0xc0 {
            after.get_or_insert(at + 2);
            at = (length & 0x3f) << 8 | *packet.get(at + 1)? as usize;
        } else if length < 64 {
            let label = packet.get(at + 1..at + 1 + length)?;
            labels.push(String::from_utf8_lossy(label).into_owned());
            at += 1 + length;
        } else {
            return None;
        }
    }
    None
}

/// The `key=value` strings of a TXT record.
fn text_record(data: &[u8]) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let mut at = 0;
    while let Some(&length) = data.get(at) {
        let Some(entry) = data.get(at + 1..at + 1 + length as usize) else {
            break;
        };
        let entry = String::from_utf8_lossy(entry);
        if let Some((k, v)) = entry.split_once('=') {
            found.insert(k.to_ascii_lowercase(), v.to_string());
        }
        at += 1 + length as usize;
    }
    found
}

#[derive(Default)]
struct Answers {
    services: Vec<String>,
    /// By lower-case name: the port and the host of each service.
    places: HashMap<String, (u16, String)>,
    hosts: HashMap<String, Ipv4Addr>,
    texts: HashMap<String, HashMap<String, String>>,
}

fn records(packet: &[u8]) -> Option<Answers> {
    let count = |at: usize| Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]));
    let questions = count(4)?;
    let records = count(6)? as usize + count(8)? as usize + count(10)? as usize;
    let mut at = 12;
    for _ in 0..questions {
        at = read_name(packet, at)?.1 + 4;
    }
    let mut found = Answers::default();
    for _ in 0..records {
        let (name, next) = read_name(packet, at)?;
        let head = packet.get(next..next + 10)?;
        let kind = u16::from_be_bytes([head[0], head[1]]);
        let start = next + 10;
        let data = packet.get(start..start + u16::from_be_bytes([head[8], head[9]]) as usize)?;
        let key = name.to_ascii_lowercase();
        match kind {
            12 if key == SERVICE || key == AIRPLAY => {
                found.services.push(read_name(packet, start)?.0);
            }
            33 if data.len() >= 6 => {
                let host = read_name(packet, start + 6)?.0.to_ascii_lowercase();
                found
                    .places
                    .insert(key, (u16::from_be_bytes([data[4], data[5]]), host));
            }
            1 if data.len() == 4 => {
                let address = Ipv4Addr::new(data[0], data[1], data[2], data[3]);
                found.hosts.insert(key, address);
            }
            16 => {
                found.texts.insert(key, text_record(data));
            }
            _ => {}
        }
        at = start + data.len();
    }
    Some(found)
}

/// The devices in one mDNS answer. One without an address record is where the answer came from.
pub fn parse_answer(packet: &[u8], from: IpAddr) -> Vec<Device> {
    let Some(found) = records(packet) else {
        return Vec::new();
    };
    let mut names = found.services.clone();
    let ends = [SERVICE, AIRPLAY].map(|s| format!(".{s}"));
    for key in (found.places.keys()).filter(|k| ends.iter().any(|e| k.ends_with(e))) {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(key)) {
            names.push(key.clone());
        }
    }
    let empty = HashMap::new();
    let mut devices: Vec<Device> = names
        .iter()
        .map(|instance| {
            let key = instance.to_ascii_lowercase();
            let airplay = key.ends_with(&ends[1]);
            let (port, host) = found
                .places
                .get(&key)
                .cloned()
                .unwrap_or((if airplay { 5000 } else { 8009 }, String::new()));
            let ip = found.hosts.get(&host).map_or(from, |a| IpAddr::V4(*a));
            let text = found.texts.get(&key).unwrap_or(&empty);
            if airplay {
                let short = &instance[..instance.len() - ends[1].len()];
                let (id, name) = short.split_once('@').unwrap_or((short, short));
                return Device {
                    id: format!("airplay:{}", id.to_ascii_lowercase()),
                    name: name.trim().to_string(),
                    model: text.get("am").cloned().unwrap_or_default(),
                    address: SocketAddr::new(ip, port),
                    way: Way::AirPlay(airplay::Wants::read(text)),
                };
            }
            let short = instance.split('.').next().unwrap_or_default();
            Device {
                id: text.get("id").cloned().unwrap_or(key),
                name: text.get("fn").map_or(short, |n| n.trim()).to_string(),
                model: text.get("md").cloned().unwrap_or_default(),
                address: SocketAddr::new(ip, port),
                way: Way::Cast,
            }
        })
        .collect();
    devices.dedup_by(|a, b| a.id == b.id);
    devices
}

/// A socket on each network of this device, to ask which speakers are there.
pub fn sockets() -> Vec<UdpSocket> {
    let mut addresses = lan::addresses();
    if addresses.is_empty() {
        addresses.push(Ipv4Addr::UNSPECIFIED);
    }
    (addresses.iter())
        .filter_map(|&a| {
            let socket = UdpSocket::bind((a, 0)).ok()?;
            socket
                .set_read_timeout(Some(Duration::from_millis(50)))
                .ok()?;
            Some(socket)
        })
        .collect()
}

/// Asks every network which devices are there, in each of the three ways, and waits for the
/// answers.
pub fn discover(wait: Duration) -> Vec<Device> {
    let (mut found, others) = std::thread::scope(|s| {
        let dlna = s.spawn(move || dlna::discover(wait));
        (discover_mdns(wait), dlna.join().unwrap_or_default())
    });
    found.extend(others);
    found.sort_by_key(|d| (d.name.to_lowercase(), d.way.name()));
    found
}

fn discover_mdns(wait: Duration) -> Vec<Device> {
    // From a port other than 5353, devices answer straight to it: no need to join the group.
    let sockets = sockets();
    let mut found: Vec<Device> = Vec::new();
    let mut buffer = [0; 9000];
    let start = Instant::now();
    let mut asked = 0;
    while start.elapsed() < wait {
        // Twice, as a question on the network may be lost.
        if asked < 2 && start.elapsed() >= wait / 3 * asked {
            asked += 1;
            for socket in &sockets {
                for service in [SERVICE, AIRPLAY] {
                    let _ = socket.send_to(&query(service), MDNS);
                }
            }
        }
        for socket in &sockets {
            while let Ok((n, from)) = socket.recv_from(&mut buffer) {
                for device in parse_answer(&buffer[..n], from.ip()) {
                    if !found.iter().any(|f| f.id == device.id) {
                        found.push(device);
                    }
                }
            }
        }
    }
    found
}

/// The speakers on the network, looked for on a thread of their own.
#[derive(Default)]
pub struct Finder {
    found: Arc<Mutex<Vec<Device>>>,
    busy: Arc<AtomicBool>,
    last: Option<Instant>,
}

impl Finder {
    /// Looks again, unless it did a moment ago and `now` is false.
    pub fn look(&mut self, ctx: &eframe::egui::Context, now: bool) {
        let recent = self.last.is_some_and(|t| t.elapsed() < LOOK_AGAIN);
        if self.busy.load(SeqCst) || (recent && !now) {
            return;
        }
        self.last = Some(Instant::now());
        self.busy.store(true, SeqCst);
        let (found, busy, ctx) = (self.found.clone(), self.busy.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("cast search".into())
            .spawn(move || {
                *lock(&found) = discover(SEARCH);
                busy.store(false, SeqCst);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.busy.store(false, SeqCst);
        }
    }

    pub fn devices(&self) -> Vec<Device> {
        lock(&self.found).clone()
    }

    /// Shows these instead of looking, in the tests of the screens.
    #[allow(dead_code)]
    pub fn plant(&mut self, devices: Vec<Device>) {
        *lock(&self.found) = devices;
        self.last = Some(Instant::now());
    }

    pub fn searching(&self) -> bool {
        self.busy.load(SeqCst)
    }
}

pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// Opens the connection, and says which address of this PC the speaker sees.
type Connect = Box<dyn FnOnce() -> io::Result<(Box<dyn Stream>, IpAddr)> + Send>;

/// What the player asks of what plays the music.
pub enum Order {
    Load(Arc<Track>, f64),
    Play,
    Pause,
    Seek(f64),
    Volume(f32),
}

/// The orders that were waiting, only the last of each kind.
#[derive(Default)]
pub struct Wishes {
    pub load: Option<(Arc<Track>, f64)>,
    pub play: Option<bool>,
    pub seek: Option<f64>,
    pub volume: Option<f32>,
}

impl Wishes {
    /// `None` once the orders ended. A jump in the track being loaded is part of the load.
    pub fn take(orders: &Receiver<Order>) -> Option<Wishes> {
        let mut w = Wishes::default();
        loop {
            match orders.try_recv() {
                Ok(Order::Load(track, at)) => (w.load, w.seek) = (Some((track, at)), None),
                Ok(Order::Play) => w.play = Some(true),
                Ok(Order::Pause) => w.play = Some(false),
                Ok(Order::Seek(at)) => match &mut w.load {
                    Some(l) => l.1 = at,
                    None => w.seek = Some(at),
                },
                Ok(Order::Volume(v)) => w.volume = Some(v),
                Err(TryRecvError::Empty) => return Some(w),
                Err(TryRecvError::Disconnected) => return None,
            }
        }
    }
}

/// How the thread of a speaker tells the player what happens.
#[derive(Clone, Copy)]
pub struct Teller<'a> {
    events: &'a Sender<Event>,
    wake: &'a dyn Fn(),
}

impl Teller<'_> {
    pub fn tell(&self, event: Event) {
        let _ = self.events.send(event);
        (self.wake)();
    }
}

/// What happened where the music plays.
pub enum Event {
    Connected,
    Playing(bool),
    Position(f64),
    Volume(f32),
    Finished,
    Failed(String),
    /// The device does not take music from sixhz, for this reason.
    Refused(String),
    Lost(String),
}

/// What the player must act on.
#[derive(Debug, PartialEq)]
pub enum Note {
    Finished,
    Failed(String),
    Refused(String),
    /// The connection ended, or never began.
    Lost {
        connected: bool,
    },
}

/// What the speaker last said, and what was asked of it since.
struct Seen {
    playing: bool,
    position: f64,
    at: Instant,
    volume: f32,
    /// A track is on the speaker, playing or paused.
    loaded: bool,
    connected: bool,
}

/// Playback on a speaker. Dropping it stops the music there.
pub struct Cast {
    pub device: Device,
    orders: Sender<Order>,
    events: Mutex<Receiver<Event>>,
    seen: Mutex<Seen>,
}

impl Cast {
    pub fn connect(
        device: Device,
        media: Arc<MediaServer>,
        volume: f32,
        wake: impl Fn() + Send + 'static,
    ) -> Cast {
        let (address, name) = (device.address, device.name.clone());
        match device.way.clone() {
            Way::Dlna(services) => {
                Cast::spawn(device, volume, wake, move |orders, events, wake| {
                    dlna::play(&services, address, media, orders, Teller { events, wake })
                })
            }
            Way::AirPlay(wants) => {
                Cast::spawn(device, volume, wake, move |orders, events, wake| {
                    let teller = Teller { events, wake };
                    airplay::play(&name, address, wants, media.sources(), orders, teller)
                })
            }
            Way::Cast | Way::Browser => {
                let connect = Box::new(move || lan::tls(address));
                Cast::start(device, connect, media, volume, wake)
            }
        }
    }

    fn start(
        device: Device,
        connect: Connect,
        media: Arc<MediaServer>,
        volume: f32,
        wake: impl Fn() + Send + 'static,
    ) -> Cast {
        Cast::spawn(device, volume, wake, move |orders, events, wake| {
            let (stream, host) = connect().map_err(|e| format!("could not connect: {e}"))?;
            Session::new(stream, host, media, events, wake).run(orders)
        })
    }

    /// Music played by `play`, on a thread of its own: it takes the orders and tells what happens,
    /// until the orders end, or it returns why the music could not go on there.
    pub fn spawn(
        device: Device,
        volume: f32,
        wake: impl Fn() + Send + 'static,
        play: impl FnOnce(&Receiver<Order>, &Sender<Event>, &dyn Fn()) -> Result<(), String>
        + Send
        + 'static,
    ) -> Cast {
        let (orders, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || {
                if let Err(reason) = play(&rx, &tx, &wake) {
                    let _ = tx.send(Event::Lost(reason));
                    wake();
                }
            })
            .expect("start the cast thread");
        Cast {
            device,
            orders,
            events: Mutex::new(events),
            seen: Mutex::new(Seen {
                playing: false,
                position: 0.0,
                at: Instant::now(),
                volume,
                loaded: false,
                connected: false,
            }),
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        lock(&self.seen)
    }

    fn order(&self, order: Order) {
        // A thread that ended has already said why.
        let _ = self.orders.send(order);
    }

    pub fn load(&self, track: Arc<Track>, position: f64) {
        self.order(Order::Load(track, position));
        let mut s = self.seen();
        (s.position, s.at, s.loaded) = (position, Instant::now(), true);
    }

    pub fn play(&self) {
        self.order(Order::Play);
        let mut s = self.seen();
        (s.playing, s.at) = (true, Instant::now());
    }

    pub fn pause(&self) {
        let position = self.position();
        self.order(Order::Pause);
        let mut s = self.seen();
        (s.playing, s.position) = (false, position);
    }

    pub fn seek(&self, position: f64) {
        self.order(Order::Seek(position));
        let mut s = self.seen();
        (s.position, s.at) = (position, Instant::now());
    }

    pub fn set_volume(&self, volume: f32) {
        self.order(Order::Volume(volume));
        self.seen().volume = volume;
    }

    pub fn playing(&self) -> bool {
        self.seen().playing
    }

    pub fn loaded(&self) -> bool {
        self.seen().loaded
    }

    pub fn volume(&self) -> f32 {
        self.seen().volume
    }

    /// Where the speaker is now, counting the time since it last said.
    pub fn position(&self) -> f64 {
        let s = self.seen();
        let since = if s.playing {
            s.at.elapsed().as_secs_f64()
        } else {
            0.0
        };
        s.position + since
    }

    /// Takes in what the speaker said.
    pub fn update(&self) -> Vec<Note> {
        let mut notes = Vec::new();
        for event in lock(&self.events).try_iter() {
            let now = self.position();
            let mut s = self.seen();
            match event {
                Event::Connected => s.connected = true,
                Event::Playing(playing) => {
                    (s.playing, s.position, s.at) = (playing, now, Instant::now())
                }
                Event::Position(at) => (s.position, s.at) = (at, Instant::now()),
                Event::Volume(v) => s.volume = v,
                Event::Finished => {
                    (s.playing, s.loaded) = (false, false);
                    notes.push(Note::Finished);
                }
                Event::Failed(text) => {
                    (s.playing, s.loaded) = (false, false);
                    notes.push(Note::Failed(text));
                }
                Event::Refused(text) => {
                    (s.playing, s.loaded) = (false, false);
                    notes.push(Note::Refused(text));
                }
                Event::Lost(reason) => {
                    let what = if self.device.is_browser() {
                        "the browser"
                    } else {
                        "the speaker"
                    };
                    crate::log::write(&format!("{what} {}: {reason}", self.device.model));
                    s.playing = false;
                    notes.push(Note::Lost {
                        connected: s.connected,
                    });
                }
            }
        }
        notes
    }
}

/// The thread's side of the connection.
struct Session<'a> {
    stream: Box<dyn Stream>,
    /// This PC, as the speaker reaches it.
    host: IpAddr,
    media: Arc<MediaServer>,
    events: &'a Sender<Event>,
    wake: &'a dyn Fn(),
    buffer: Vec<u8>,
    request: u64,
    /// The transport and session ids of the receiver app.
    app: Option<(String, String)>,
    media_session: Option<i64>,
    /// The request of the last LOAD, until the speaker answers it.
    loading: Option<u64>,
    /// A track to load once the app runs.
    pending: Option<(Arc<Track>, f64)>,
    /// A seek asked for while the track was loading.
    late_seek: Option<f64>,
    wanted: bool,
    heard: Instant,
    pinged: Instant,
}

impl<'a> Session<'a> {
    fn new(
        stream: Box<dyn Stream>,
        host: IpAddr,
        media: Arc<MediaServer>,
        events: &'a Sender<Event>,
        wake: &'a dyn Fn(),
    ) -> Session<'a> {
        Session {
            stream,
            host,
            media,
            events,
            wake,
            buffer: Vec::new(),
            request: 0,
            app: None,
            media_session: None,
            loading: None,
            pending: None,
            late_seek: None,
            wanted: false,
            heard: Instant::now(),
            pinged: Instant::now(),
        }
    }

    /// Until the orders end, which is `Ok`, or the speaker is lost, which says why.
    fn run(&mut self, orders: &Receiver<Order>) -> Result<(), String> {
        self.send(PLATFORM, CONNECTION, json!({ "type": "CONNECT" }))?;
        let id = self.next_request();
        self.send(
            PLATFORM,
            RECEIVER,
            json!({ "type": "LAUNCH", "appId": APP, "requestId": id }),
        )?;
        loop {
            self.read()?;
            if !self.obey(orders)? {
                self.stop();
                return Ok(());
            }
            if self.pinged.elapsed() >= PING {
                self.pinged = Instant::now();
                self.send(PLATFORM, HEARTBEAT, json!({ "type": "PING" }))?;
            }
            if self.heard.elapsed() > SILENCE {
                return Err("silent".into());
            }
        }
    }

    fn next_request(&mut self) -> u64 {
        self.request += 1;
        self.request
    }

    fn send(&mut self, to: &str, namespace: &str, payload: Value) -> Result<(), String> {
        let bytes = Message::new(to, namespace, &payload).encode();
        self.stream.write_all(&bytes).map_err(|e| e.to_string())
    }

    fn tell(&self, event: Event) {
        let _ = self.events.send(event);
        (self.wake)();
    }

    fn read(&mut self) -> Result<(), String> {
        let mut chunk = [0; 8192];
        match self.stream.read(&mut chunk) {
            Ok(0) => return Err("closed".into()),
            Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
        while let Some(message) = take_message(&mut self.buffer)? {
            self.heard = Instant::now();
            self.handle(&message)?;
        }
        Ok(())
    }

    fn handle(&mut self, m: &Message) -> Result<(), String> {
        let payload: Value = serde_json::from_str(&m.payload).unwrap_or_default();
        let kind = payload["type"].as_str().unwrap_or_default();
        match (m.namespace.as_str(), kind) {
            (HEARTBEAT, "PING") => self.send(&m.source, HEARTBEAT, json!({ "type": "PONG" })),
            (RECEIVER, "RECEIVER_STATUS") => self.receiver_status(&payload["status"]),
            (RECEIVER, "LAUNCH_ERROR") => Err(format!("launch refused: {payload}")),
            (CONNECTION, "CLOSE") => Err("closed by the speaker".into()),
            (MEDIA, "MEDIA_STATUS") => self.media_status(&payload),
            (MEDIA, "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST")
                if payload["requestId"].as_u64() == self.loading =>
            {
                self.loading = None;
                self.tell(Event::Failed(
                    "A caixa não conseguiu tocar esta faixa.".into(),
                ));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn receiver_status(&mut self, status: &Value) -> Result<(), String> {
        if let Some(level) = status["volume"]["level"].as_f64() {
            self.tell(Event::Volume(level as f32));
        }
        let apps = status["applications"].as_array();
        let ours = apps.and_then(|a| a.iter().find(|a| a["appId"] == APP));
        match (ours, &self.app) {
            (Some(app), None) => {
                let transport = app["transportId"].as_str().unwrap_or_default().to_string();
                let session = app["sessionId"].as_str().unwrap_or_default().to_string();
                self.send(&transport, CONNECTION, json!({ "type": "CONNECT" }))?;
                self.app = Some((transport, session));
                self.tell(Event::Connected);
                if let Some(pending) = self.pending.take() {
                    self.load(pending)?;
                }
                Ok(())
            }
            (None, Some(_)) => Err("another app took the speaker".into()),
            _ => Ok(()),
        }
    }

    fn media_status(&mut self, payload: &Value) -> Result<(), String> {
        let Some(status) = payload["status"].as_array().and_then(|s| s.first()) else {
            return Ok(());
        };
        let id = status["mediaSessionId"].as_i64();
        let state = status["playerState"].as_str().unwrap_or_default();
        if self.loading.is_some() && payload["requestId"].as_u64() == self.loading {
            self.loading = None;
            self.media_session = id;
            // Asked for while the track was loading.
            if self.wanted && state == "PAUSED" {
                self.media_command("PLAY", None)?;
            }
            if let Some(at) = self.late_seek.take() {
                self.media_command("SEEK", Some(at))?;
            }
        } else if self.loading.is_some() || id != self.media_session {
            // About a track that is no longer the one playing.
            return Ok(());
        }
        if let Some(at) = status["currentTime"].as_f64() {
            self.tell(Event::Position(at));
        }
        match (state, status["idleReason"].as_str()) {
            ("PLAYING" | "BUFFERING", _) => self.tell(Event::Playing(true)),
            ("PAUSED", _) => self.tell(Event::Playing(false)),
            ("IDLE", Some("FINISHED")) => {
                self.media_session = None;
                self.tell(Event::Finished);
            }
            ("IDLE", Some("ERROR")) => {
                self.media_session = None;
                self.tell(Event::Failed(
                    "A caixa não conseguiu tocar esta faixa.".into(),
                ));
            }
            ("IDLE", Some("CANCELLED")) => {
                self.media_session = None;
                self.tell(Event::Playing(false));
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes every order waiting, so that only the last of each kind is sent. False when they end.
    fn obey(&mut self, orders: &Receiver<Order>) -> Result<bool, String> {
        let Some(Wishes {
            load,
            play,
            seek,
            volume,
        }) = Wishes::take(orders)
        else {
            return Ok(false);
        };
        if let Some(play) = play {
            self.wanted = play;
        }
        if let Some(level) = volume {
            let id = self.next_request();
            let payload =
                json!({ "type": "SET_VOLUME", "volume": { "level": level }, "requestId": id });
            self.send(PLATFORM, RECEIVER, payload)?;
        }
        if let Some(load) = load {
            match self.app {
                Some(_) => self.load(load)?,
                None => self.pending = Some(load),
            }
        } else if let Some(at) = seek {
            if let Some((_, position)) = &mut self.pending {
                *position = at;
            }
            if self.loading.is_some() {
                self.late_seek = Some(at);
            }
            self.media_command("SEEK", Some(at))?;
        }
        // Otherwise the LOAD that is unanswered carries it.
        if play.is_some() && self.loading.is_none() {
            self.media_command(if self.wanted { "PLAY" } else { "PAUSE" }, None)?;
        }
        Ok(true)
    }

    /// PLAY, PAUSE or SEEK, for the track on the speaker.
    fn media_command(&mut self, kind: &str, at: Option<f64>) -> Result<(), String> {
        let (Some(media), Some(_)) = (self.media_session, &self.app) else {
            return Ok(());
        };
        let transport = self.app.as_ref().map(|a| a.0.clone()).unwrap_or_default();
        let id = self.next_request();
        let mut payload = json!({ "type": kind, "mediaSessionId": media, "requestId": id });
        if let Some(at) = at {
            payload["currentTime"] = json!(at);
        }
        self.send(&transport, MEDIA, payload)
    }

    fn load(&mut self, (track, at): (Arc<Track>, f64)) -> Result<(), String> {
        let Some((transport, session)) = self.app.clone() else {
            return Ok(());
        };
        let served = match self.media.offer(&track, &SPEAKER) {
            Ok(served) => served,
            Err(e) => {
                self.tell(Event::Failed(format!("“{}”: {e}", track.title)));
                return Ok(());
            }
        };
        let base = format!("http://{}", SocketAddr::new(self.host, self.media.port()));
        let mut metadata = json!({
            "metadataType": 3,
            "title": track.title,
            "artist": track.artist,
            "albumName": track.album,
            "albumArtist": track.album_artist,
        });
        if let Some(cover) = &served.cover {
            metadata["images"] = json!([{ "url": format!("{base}{cover}") }]);
        }
        let id = self.next_request();
        let payload = json!({
            "type": "LOAD",
            "requestId": id,
            "sessionId": session,
            "media": {
                "contentId": format!("{base}{}", served.audio),
                "contentType": served.kind,
                "streamType": "BUFFERED",
                "duration": track.seconds,
                "metadata": metadata,
            },
            "autoplay": self.wanted,
            "currentTime": at,
        });
        self.send(&transport, MEDIA, payload)?;
        (self.loading, self.media_session, self.late_seek) = (Some(id), None, None);
        Ok(())
    }

    /// Ends the music on the speaker, as the listener chose another output or closed the app.
    fn stop(&mut self) {
        if let Some((transport, session)) = self.app.take() {
            let id = self.next_request();
            let stop = json!({ "type": "STOP", "sessionId": session, "requestId": id });
            let _ = self.send(PLATFORM, RECEIVER, stop);
            let _ = self.send(&transport, CONNECTION, json!({ "type": "CLOSE" }));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::cast_media::tests::{flac, server};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn a_message_comes_back_as_it_was_sent() {
        let m = Message::new("web-1", MEDIA, &json!({ "type": "PLAY", "requestId": 3 }));
        let bytes = m.encode();
        let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(length, bytes.len() - 4);
        assert_eq!(Message::decode(&bytes[4..]), Some(m.clone()));
        // The fields a sender always writes, in order, as other Cast software expects them.
        assert_eq!(&bytes[4..8], &[0x08, 0x00, 0x12, 8]);
        assert_eq!(&bytes[8..16], b"sender-0");
        let mut buffer = bytes.clone();
        buffer.extend_from_slice(&bytes[..6]);
        assert_eq!(take_message(&mut buffer), Ok(Some(m)));
        assert_eq!(
            take_message(&mut buffer),
            Ok(None),
            "half a message is not one"
        );
        assert_eq!(buffer.len(), 6);
    }

    #[test]
    fn unknown_fields_are_skipped_and_broken_ones_refused() {
        let mut body = vec![0x08, 0x00];
        // A field 7 of bytes, a long varint in field 5, and a fixed 64-bit field 9.
        put_field(&mut body, 7, b"\x01\x02");
        body.extend([5 << 3, 0x80, 0x01, 9 << 3 | 1, 1, 2, 3, 4, 5, 6, 7, 8]);
        put_field(&mut body, 6, "{\"a\":\"é\"}".as_bytes());
        let m = Message::decode(&body).unwrap();
        assert_eq!(m.payload, "{\"a\":\"é\"}");
        assert_eq!(Message::decode(&body[..body.len() - 1]), None);
        let mut huge = (MAX_MESSAGE as u32 + 1).to_be_bytes().to_vec();
        huge.extend([0; 8]);
        assert!(take_message(&mut huge).is_err());
    }

    /// An answer like a Nest speaker's, with the names shortened by pointers.
    fn answer() -> Vec<u8> {
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
        let name = |p: &mut Vec<u8>, labels: &[&str]| {
            for l in labels {
                p.push(l.len() as u8);
                p.extend_from_slice(l.as_bytes());
            }
        };
        let record = |p: &mut Vec<u8>, kind: u16, data: &[u8]| {
            p.extend(kind.to_be_bytes());
            p.extend([0x80, 1, 0, 0, 0, 120]);
            p.extend((data.len() as u16).to_be_bytes());
            p.extend_from_slice(data);
        };
        // The service, at 12.
        name(&mut p, &["_googlecast", "_tcp", "local"]);
        p.push(0);
        let mut data = Vec::new();
        name(&mut data, &["Nest-Audio-0a1b"]);
        data.extend([0xc0, 12]);
        // PTR: the instance is its data, after the 10 bytes of the record's head.
        let instance = (p.len() + 10) as u8;
        record(&mut p, 12, &data);
        // TXT
        p.extend([0xc0, instance]);
        let mut txt = Vec::new();
        for entry in [
            "id=0a1b2c",
            "md=Google Nest Audio",
            "fn=Sala de estar",
            "bad",
        ] {
            txt.push(entry.len() as u8);
            txt.extend_from_slice(entry.as_bytes());
        }
        record(&mut p, 16, &txt);
        // SRV, to the host.
        p.extend([0xc0, instance]);
        let mut srv = vec![0, 0, 0, 0, 0x1f, 0x49];
        name(&mut srv, &["0a1b2c"]);
        // "local", in the name of the service.
        srv.extend([0xc0, 29]);
        let host = p.len() + 10 + 6;
        record(&mut p, 33, &srv);
        // A, for that host.
        p.extend([0xc0, host as u8]);
        record(&mut p, 1, &[192, 168, 0, 42]);
        p
    }

    #[test]
    fn an_mdns_answer_gives_the_name_model_and_address_of_the_speaker() {
        let from = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 99));
        let devices = parse_answer(&answer(), from);
        assert_eq!(
            devices,
            vec![Device {
                id: "0a1b2c".into(),
                name: "Sala de estar".into(),
                model: "Google Nest Audio".into(),
                address: "192.168.0.42:8009".parse().unwrap(),
                way: Way::Cast,
            }]
        );
        // Without the address record, the speaker is where the answer came from.
        let packet = answer();
        let mut cut = packet[..packet.len() - 16].to_vec();
        cut[11] = 2;
        assert_eq!(
            parse_answer(&cut, from)[0].address,
            "192.168.0.99:8009".parse().unwrap()
        );
        // Damaged answers give nothing, and pointers in a loop end.
        assert!(parse_answer(&packet[..40], from).is_empty());
        let mut looped = packet.clone();
        looped[12..14].copy_from_slice(&[0xc0, 12]);
        assert!(parse_answer(&looped, from).is_empty());
    }

    #[test]
    fn the_question_asks_for_cast_devices() {
        let q = query(SERVICE);
        assert_eq!(&q[4..6], &[0, 1]);
        assert_eq!(read_name(&q, 12).unwrap().0, SERVICE);
        assert_eq!(&q[q.len() - 4..], &[0, 12, 0x80, 1]);
    }

    /// A speaker on this PC, without TLS, that answers like the Default Media Receiver.
    pub struct FakeSpeaker {
        /// "namespace type" and the payload of each message it got.
        pub heard: Receiver<(String, Value)>,
        say: Sender<Value>,
        port: u16,
    }

    impl FakeSpeaker {
        pub fn start() -> FakeSpeaker {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let (heard_tx, heard) = mpsc::channel();
            let (say, said) = mpsc::channel::<Value>();
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_millis(20)))
                    .unwrap();
                fake_speaker(&mut stream, &heard_tx, &said);
            });
            FakeSpeaker { heard, say, port }
        }

        pub fn cast(&self, media: Arc<MediaServer>) -> Cast {
            let device = Device {
                id: "fake".into(),
                name: "Caixa de teste".into(),
                model: "Teste".into(),
                address: SocketAddr::from(([127, 0, 0, 1], self.port)),
                way: Way::Cast,
            };
            let address = device.address;
            let connect: Connect = Box::new(move || {
                let tcp = TcpStream::connect(address)?;
                tcp.set_read_timeout(Some(POLL))?;
                Ok((
                    Box::new(tcp) as Box<dyn Stream>,
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                ))
            });
            Cast::start(device, connect, media, 0.5, || {})
        }

        /// The next message of this type, skipping the others.
        pub fn expect(&self, what: &str) -> Value {
            let until = Instant::now() + Duration::from_secs(10);
            while let Ok((kind, payload)) = self.heard.recv_timeout(until - Instant::now()) {
                if kind == what {
                    return payload;
                }
            }
            panic!("the speaker never got {what}");
        }

        /// Ends the track playing, as the speaker does at its end.
        pub fn finish(&self) {
            let status =
                json!({ "mediaSessionId": 7, "playerState": "IDLE", "idleReason": "FINISHED" });
            self.say.send(status).unwrap();
        }
    }

    fn fake_speaker(
        stream: &mut TcpStream,
        heard: &Sender<(String, Value)>,
        said: &Receiver<Value>,
    ) {
        let mut buffer = Vec::new();
        let mut chunk = [0; 4096];
        let reply = |stream: &mut TcpStream, from: &str, namespace: &str, payload: Value| {
            let m = Message {
                source: from.into(),
                destination: SENDER.into(),
                namespace: namespace.into(),
                payload: payload.to_string(),
            };
            stream.write_all(&m.encode())
        };
        let media_status = |request: &Value, state: &str, at: f64| {
            json!({ "type": "MEDIA_STATUS", "requestId": request, "status": [{
                "mediaSessionId": 7, "playerState": state, "currentTime": at }] })
        };
        let mut at = 0.0;
        loop {
            for status in said.try_iter() {
                let payload = json!({ "type": "MEDIA_STATUS", "requestId": 0, "status": [status] });
                if reply(stream, "web-1", MEDIA, payload).is_err() {
                    return;
                }
            }
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return,
            }
            while let Ok(Some(m)) = take_message(&mut buffer) {
                let p: Value = serde_json::from_str(&m.payload).unwrap();
                let kind = p["type"].as_str().unwrap_or_default().to_string();
                let request = p["requestId"].clone();
                let answer = match kind.as_str() {
                    "LAUNCH" => Some((
                        PLATFORM,
                        RECEIVER,
                        json!({ "type": "RECEIVER_STATUS",
                        "requestId": request, "status": { "volume": { "level": 0.3 },
                        "applications": [{ "appId": APP, "transportId": "web-1", "sessionId": "s-1" }] } }),
                    )),
                    "LOAD" => {
                        at = p["currentTime"].as_f64().unwrap_or(0.0);
                        let state = if p["autoplay"] == true {
                            "PLAYING"
                        } else {
                            "PAUSED"
                        };
                        Some(("web-1", MEDIA, media_status(&request, state, at)))
                    }
                    "PLAY" => Some(("web-1", MEDIA, media_status(&request, "PLAYING", at))),
                    "PAUSE" => Some(("web-1", MEDIA, media_status(&request, "PAUSED", at))),
                    "SEEK" => {
                        at = p["currentTime"].as_f64().unwrap_or(0.0);
                        Some(("web-1", MEDIA, media_status(&request, "PLAYING", at)))
                    }
                    _ => None,
                };
                let _ = heard.send((
                    format!(
                        "{} {kind}",
                        m.namespace.rsplit('.').next().unwrap_or_default()
                    ),
                    p,
                ));
                if let Some((from, namespace, payload)) = answer
                    && reply(stream, from, namespace, payload).is_err()
                {
                    return;
                }
            }
        }
    }

    fn settle(cast: &Cast, done: impl Fn(&Cast) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done(cast) {
            cast.update();
            assert!(Instant::now() < until, "the speaker did not answer");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_track_is_launched_loaded_paused_and_moved_on_the_speaker() {
        let speaker = FakeSpeaker::start();
        let path = crate::decode::tests::temp("cast-session.flac");
        std::fs::write(&path, b"fLaC").unwrap();
        let cast = speaker.cast(server());
        cast.load(flac(&path, "Primeira"), 12.0);
        cast.play();
        assert_eq!(speaker.expect("connection CONNECT")["type"], "CONNECT");
        assert_eq!(speaker.expect("receiver LAUNCH")["appId"], APP);
        speaker.expect("connection CONNECT");
        let load = speaker.expect("media LOAD");
        assert_eq!(load["sessionId"], "s-1");
        assert_eq!(
            load["autoplay"], true,
            "the play asked for with it was lost"
        );
        assert_eq!(load["currentTime"], 12.0);
        assert_eq!(load["media"]["contentType"], "audio/flac");
        assert_eq!(load["media"]["metadata"]["title"], "Primeira");
        assert_eq!(load["media"]["metadata"]["artist"], "Artista");
        let url = load["media"]["contentId"].as_str().unwrap();
        assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/audio.flac"));
        settle(&cast, |c| c.playing() && (c.volume() - 0.3).abs() < 1e-6);

        cast.pause();
        assert_eq!(speaker.expect("media PAUSE")["mediaSessionId"], 7);
        cast.seek(80.0);
        assert_eq!(speaker.expect("media SEEK")["currentTime"], 80.0);
        settle(&cast, |c| c.playing() && c.position() >= 80.0);
        cast.set_volume(0.6);
        assert_eq!(
            speaker.expect("receiver SET_VOLUME")["volume"]["level"],
            0.6f32 as f64
        );

        speaker.finish();
        let until = Instant::now() + Duration::from_secs(10);
        while !cast.update().contains(&Note::Finished) {
            assert!(Instant::now() < until, "the end of the track was not seen");
        }
        drop(cast);
        assert_eq!(speaker.expect("receiver STOP")["sessionId"], "s-1");
    }

    #[test]
    fn a_speaker_that_cannot_be_reached_is_reported_as_never_connected() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let device = Device {
            id: "x".into(),
            name: "Longe".into(),
            model: String::new(),
            address,
            way: Way::Cast,
        };
        let cast = Cast::connect(device, server(), 0.5, || {});
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if cast.update().contains(&Note::Lost { connected: false }) {
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_airplay_speaker_gives_its_name_after_its_number() {
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 2];
        let name = |p: &mut Vec<u8>, labels: &[&str]| {
            for l in labels {
                p.push(l.len() as u8);
                p.extend_from_slice(l.as_bytes());
            }
            p.push(0);
        };
        let instance = ["0A1B2C3D4E5F@Sala 2.1", "_raop", "_tcp", "local"];
        let mut srv = vec![0, 0, 0, 0, 0x13, 0x8c];
        name(&mut srv, &["sala", "local"]);
        let mut pointed = Vec::new();
        name(&mut pointed, &instance);
        for (kind, data) in [
            (12u16, pointed),
            (33, srv),
            (16, b"\x06et=0,1\x10am=AirPort10,115".to_vec()),
        ] {
            let owner = if kind == 12 {
                &instance[1..]
            } else {
                &instance[..]
            };
            name(&mut p, owner);
            p.extend(kind.to_be_bytes());
            p.extend([0x80, 1, 0, 0, 0, 120]);
            p.extend((data.len() as u16).to_be_bytes());
            p.extend(data);
        }
        let from = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 99));
        let found = parse_answer(&p, from);
        let d = &found[0];
        assert_eq!(
            (d.id.as_str(), d.name.as_str()),
            ("airplay:0a1b2c3d4e5f", "Sala 2.1")
        );
        assert_eq!(d.about(), "AirPlay, AirPort10,115");
        assert_eq!(d.address, "192.168.0.99:5004".parse().unwrap());
        assert!(matches!(d.way, Way::AirPlay(_)) && found.len() == 1);
    }
}
