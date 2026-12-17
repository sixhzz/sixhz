//! Plays on AirPlay speakers, the first kind of it, which AirPort Express, many receivers and
//! speakers and shairport-sync take: RTSP to set things up, and the sound itself over UDP, as
//! ALAC at 44.1 kHz and 16 bits, two seconds ahead of what is heard.
//!
//! AirPlay 2 alone, as on a HomePod or an Apple TV, needs a pairing that is not here: those are
//! told apart by what they answer, and the listener is told so.

use crate::cast::{Event, Order, Teller, Wishes};
use crate::cast_media::{encode_cover, to_hex};
use crate::decode::{Source, guarded};
use crate::lan;
use crate::library::Track;
use crate::resample::{Cut, Resampler};
use crate::source::Sources;
use anyhow::{Result, anyhow};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RATE: u32 = 44_100;
/// Frames in each packet, as every sender does it.
const PACKET: usize = 352;
/// How long the sound waits in the speaker before it is heard, in frames.
const LATENCY: u64 = 88_200;
/// Packets kept to be sent again: about eight seconds.
const KEEP: usize = 1024;
const TICK: Duration = Duration::from_millis(4);
const SYNC: Duration = Duration::from_secs(1);
/// How often the speaker is asked whether it is still there.
const ALIVE: Duration = Duration::from_secs(10);
/// These speakers do not say their volume, and take that of who plays: low, so that nothing is
/// ever suddenly loud.
const VOLUME: f32 = 0.3;
const COVER: u32 = 600;
/// From 1900, as the times of NTP, to 1970.
const EPOCHS: u64 = 2_208_988_800;

/// What a speaker says it needs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wants {
    password: bool,
    /// It takes nothing without encryption.
    sealed: bool,
    /// It shows the title, the cover and the progress.
    shows: [bool; 3],
}

impl Wants {
    /// From the TXT record of the speaker.
    pub fn read(text: &HashMap<String, String>) -> Wants {
        let has = |name: &str, value: &str| {
            (text.get(name)).is_some_and(|v| v.split(',').any(|v| v.trim() == value))
        };
        Wants {
            password: has("pw", "true") || has("pw", "1"),
            sealed: text.contains_key("et") && !has("et", "0"),
            shows: ["0", "1", "2"].map(|v| has("md", v)),
        }
    }
}

type Frame = [i16; 2];
type Frames = Result<Vec<Frame>, String>;

/// Until the orders end, which is `Ok`, or the speaker is lost, which says why.
pub fn play(
    name: &str,
    address: SocketAddr,
    wants: Wants,
    sources: Sources,
    orders: &Receiver<Order>,
    teller: Teller,
) -> Result<(), String> {
    let refuse = |why: &str| {
        crate::log::write(&format!(
            "the AirPlay speaker did not take the music: {why}"
        ));
        teller.tell(Event::Refused(match why {
            "password" => format!("“{name}” pede uma senha de AirPlay, que o sixhz ainda não usa."),
            "busy" => format!("“{name}” está tocando a música de outro aparelho."),
            _ => format!(
                "“{name}” só aceita o AirPlay 2, com um pareamento que o sixhz ainda não faz."
            ),
        }));
        Ok(())
    };
    if wants.password {
        return refuse("password");
    }
    if wants.sealed {
        return refuse("encryption");
    }
    let mut rtsp = Rtsp::connect(address).map_err(|e| format!("could not connect: {e}"))?;
    let local = rtsp.local;
    let bind = || UdpSocket::bind((local.ip(), 0)).map_err(|e| e.to_string());
    let (audio, control, timing) = (bind()?, bind()?, bind()?);
    control.set_nonblocking(true).map_err(|e| e.to_string())?;
    let ports = [&control, &timing].map(|s| s.local_addr().map_or(0, |a| a.port()));
    let clock = Clock::new();
    let _time = Timekeeper::start(timing, clock)?;

    let _ = rtsp.ask("OPTIONS", &[], &[]);
    let version = if local.is_ipv4() { "IP4" } else { "IP6" };
    let sdp = format!(
        "v=0\r\no=iTunes {} 0 IN {version} {}\r\ns=iTunes\r\nc=IN {version} {}\r\nt=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\na=rtpmap:96 AppleLossless\r\n\
         a=fmtp:96 {PACKET} 0 16 40 10 14 2 255 0 0 {RATE}\r\n",
        rtsp.id,
        local.ip(),
        address.ip()
    );
    let kind = [("Content-Type", "application/sdp".to_string())];
    match rtsp.ask("ANNOUNCE", &kind, sdp.as_bytes())?.0 {
        200 => {}
        401 => return refuse("password"),
        453 => return refuse("busy"),
        status => return refuse(&format!("ANNOUNCE was answered {status}")),
    }
    let transport = format!(
        "RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={};timing_port={}",
        ports[0], ports[1]
    );
    let (status, answer) = rtsp.ask("SETUP", &[("Transport", transport)], &[])?;
    let given = answer.get("transport").cloned().unwrap_or_default();
    let port = |name: &str| {
        (given.split(';').filter_map(|p| p.split_once('=')))
            .find(|p| p.0.trim() == name)
            .and_then(|p| p.1.trim().parse::<u16>().ok())
    };
    let Some(server) = port("server_port").filter(|_| status == 200) else {
        return refuse(&format!("SETUP was answered {status}"));
    };
    rtsp.session = answer.get("session").cloned();
    let to = |socket: &UdpSocket, port: u16| {
        (socket.connect((address.ip(), port))).map_err(|e| e.to_string())
    };
    to(&audio, server)?;
    to(&control, port("control_port").unwrap_or(server))?;

    let key = lan::random_key().ok_or("no random numbers")?;
    let mut session = Session {
        rtsp,
        wants,
        sources,
        teller,
        audio,
        control,
        clock,
        ssrc: [key[0], key[1], key[2], key[3]],
        base: u32::from_be_bytes([key[4], key[5], key[6], key[7]]),
        seq: u16::from_be_bytes([key[8], key[9]]),
        sent: 0,
        history: VecDeque::new(),
        epoch: None,
        first: true,
        feed: None,
        left: VecDeque::new(),
        ended: None,
        held: None,
        origin: (0, 0.0),
        wanted: false,
        synced: Instant::now(),
        told: Instant::now(),
        alive: Instant::now(),
    };
    let range = [
        ("Range", "npt=0-".to_string()),
        ("RTP-Info", session.place()),
    ];
    let status = session.rtsp.ask("RECORD", &range, &[])?.0;
    if status != 200 {
        return refuse(&format!("RECORD was answered {status}"));
    }
    teller.tell(Event::Connected);
    session.set_volume(VOLUME)?;
    teller.tell(Event::Volume(VOLUME));
    let done = session.run(orders);
    let _ = session.rtsp.ask("TEARDOWN", &[], &[]);
    done
}

/// Times as NTP has them, from a clock that never jumps.
#[derive(Clone, Copy)]
struct Clock {
    start: Instant,
    from: Duration,
}

impl Clock {
    fn new() -> Clock {
        Clock {
            start: Instant::now(),
            from: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        }
    }

    /// Seconds in the upper half, and their fraction in the lower.
    fn now(self) -> u64 {
        let t = self.from + self.start.elapsed();
        let part = (u64::from(t.subsec_nanos()) << 32) / 1_000_000_000;
        t.as_secs().wrapping_add(EPOCHS) << 32 | part
    }
}

/// Answers the speaker when it asks what time it is here, on a thread of its own: the less it
/// waits, the better both keep time.
struct Timekeeper(Arc<AtomicBool>);

impl Timekeeper {
    fn start(socket: UdpSocket, clock: Clock) -> Result<Timekeeper, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        (socket.set_read_timeout(Some(Duration::from_millis(200)))).map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("airplay time".into())
            .spawn(move || {
                let mut question = [0; 64];
                while !s.load(SeqCst) {
                    if let Ok((n, from)) = socket.recv_from(&mut question)
                        && let Some(answer) = time_answer(&question[..n], clock.now(), clock)
                    {
                        let _ = socket.send_to(&answer, from);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Timekeeper(stop))
    }
}

impl Drop for Timekeeper {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

fn time_answer(question: &[u8], received: u64, clock: Clock) -> Option<[u8; 32]> {
    if question.len() < 32 || question[1] & 0x7f != 0x52 {
        return None;
    }
    let mut answer = [0; 32];
    answer[..4].copy_from_slice(&[0x80, 0xd3, 0, 7]);
    answer[8..16].copy_from_slice(&question[24..32]);
    answer[16..24].copy_from_slice(&received.to_be_bytes());
    answer[24..].copy_from_slice(&clock.now().to_be_bytes());
    Some(answer)
}

/// The connection that sets things up.
struct Rtsp {
    stream: TcpStream,
    local: SocketAddr,
    id: u32,
    /// Names this sender to the speaker, at random for each connection.
    sender: String,
    session: Option<String>,
    count: u32,
}

type Answer = (u16, HashMap<String, String>);

impl Rtsp {
    fn connect(address: SocketAddr) -> std::io::Result<Rtsp> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        stream.set_nodelay(true)?;
        let key = lan::random_key().ok_or(ErrorKind::Other)?;
        Ok(Rtsp {
            local: stream.local_addr()?,
            stream,
            id: u32::from_be_bytes([key[0], key[1], key[2], key[3]]),
            sender: to_hex(&key[8..]).to_uppercase(),
            session: None,
            count: 0,
        })
    }

    /// The status and the headers, with names in lower case.
    fn ask(
        &mut self,
        method: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Answer, String> {
        self.count += 1;
        let target = match method {
            "OPTIONS" => "*".into(),
            _ => match self.local {
                SocketAddr::V4(a) => format!("rtsp://{}/{}", a.ip(), self.id),
                SocketAddr::V6(a) => format!("rtsp://[{}]/{}", a.ip(), self.id),
            },
        };
        let mut text = format!(
            "{method} {target} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: {}\r\nClient-Instance: {}\r\n\
             DACP-ID: {}\r\n",
            self.count,
            crate::web::AGENT,
            self.sender,
            self.sender
        );
        for (name, value) in headers {
            text += &format!("{name}: {value}\r\n");
        }
        if let Some(session) = &self.session {
            text += &format!("Session: {session}\r\n");
        }
        if !body.is_empty() {
            text += &format!("Content-Length: {}\r\n", body.len());
        }
        text += "\r\n";
        let mut all = text.into_bytes();
        all.extend_from_slice(body);
        self.stream.write_all(&all).map_err(|e| e.to_string())?;
        self.read().map_err(|e| e.to_string())
    }

    fn read(&mut self) -> std::io::Result<Answer> {
        let mut bytes = Vec::new();
        let mut part = [0; 2048];
        loop {
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let status = (lines.next().and_then(|l| l.split(' ').nth(1)))
                    .and_then(|s| s.parse().ok())
                    .ok_or(ErrorKind::InvalidData)?;
                let headers: HashMap<String, String> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect();
                let length = headers.get("content-length");
                let length = length.and_then(|l| l.parse::<usize>().ok()).unwrap_or(0);
                if bytes.len() >= end + 4 + length.min(1 << 20) {
                    return Ok((status, headers));
                }
            }
            match self.stream.read(&mut part)? {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                n => bytes.extend_from_slice(&part[..n]),
            }
        }
    }
}

/// The sound of a track from a point on, read ahead on a thread of its own, which ends when this
/// is dropped.
struct Feed(Receiver<Frames>);

impl Feed {
    fn open(sources: Sources, track: Arc<Track>, at: f64) -> Result<Feed, String> {
        // Tenths of a second: four seconds in all.
        let (tx, rx) = mpsc::sync_channel(40);
        std::thread::Builder::new()
            .name("airplay reader".into())
            .spawn(move || {
                if let Err(e) = guarded(|| read(&sources, &track, at, &tx)) {
                    let _ = tx.send(Err(format!("“{}”: {e}", track.title)));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Feed(rx))
    }
}

/// Two channels at 44.1 kHz and 16 bits: untouched when the track is so, resampled and dithered
/// otherwise.
fn read(sources: &Sources, track: &Track, at: f64, tx: &SyncSender<Frames>) -> Result<()> {
    let mut source = Source::open(sources.open(&track.id)?, at)?;
    let mut block: Vec<i32> = Vec::new();
    let mut pair: Vec<i32> = Vec::new();
    let mut engine: Option<(u32, Resampler)> = None;
    let mut dither = Dither(0x9e37_79b9);
    let mut exact = false;
    loop {
        let Some(format) = source.next(&mut block)? else {
            if let Some((_, mut last)) = engine.take() {
                last.finish();
                send(&mut last, exact, &mut dither, tx);
            }
            return Ok(());
        };
        if engine.as_ref().is_none_or(|e| e.0 != format.rate) {
            let new = Resampler::with(Cut::Linear, format.rate, RATE, 2)
                .ok_or_else(|| anyhow!("a taxa de {} Hz não serve", format.rate))?;
            exact = format.rate == RATE && format.bits.is_some_and(|b| b <= 16);
            engine = Some((format.rate, new));
        }
        let Some((_, resampler)) = &mut engine else {
            return Ok(());
        };
        let channels = usize::from(format.channels.max(1));
        pair.clear();
        for frame in block.chunks_exact(channels) {
            pair.extend([frame[0], frame[channels.min(2) - 1]]);
        }
        resampler.push(&pair);
        if !send(resampler, exact, &mut dither, tx) {
            return Ok(());
        }
    }
}

/// Passes on what is ready. False when nobody wants it any more.
fn send(from: &mut Resampler, exact: bool, dither: &mut Dither, tx: &SyncSender<Frames>) -> bool {
    while from.ready() > 0 {
        let frames = (from.take(RATE as usize / 10).as_chunks::<2>().0.iter())
            .map(|f| f.map(|s| dither.round(s, exact)))
            .collect();
        if tx.send(Ok(frames)).is_err() {
            return false;
        }
    }
    true
}

struct Dither(u32);

impl Dither {
    fn next(&mut self) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        i64::from(self.0 >> 16)
    }

    /// The upper 16 bits, with a triangle of noise that is one step wide to each side.
    fn round(&mut self, sample: i32, exact: bool) -> i16 {
        if exact {
            return (sample >> 16) as i16;
        }
        let noisy = i64::from(sample) + self.next() - self.next() + 0x8000;
        (noisy >> 16).clamp(i16::MIN.into(), i16::MAX.into()) as i16
    }
}

/// A packet of ALAC that says that it is not compressed, as these speakers take it.
fn alac(frames: &[Frame]) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames.len() * 4 + 8);
    let (mut bits, mut count) = (0u64, 0);
    let mut put = |value: u32, size: u32| {
        bits = bits << size | u64::from(value);
        count += size;
        while count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    };
    // A pair of channels, its number and what is always zero.
    put(1, 3);
    put(0, 16);
    // The number of frames follows, no bits are left out, and nothing is compressed.
    put(0b1001, 4);
    put(frames.len() as u32, 32);
    for frame in frames {
        for sample in frame {
            put(u32::from(*sample as u16), 16);
        }
    }
    // The end, up to a whole byte.
    put(7, 3);
    put(0, 7);
    out
}

fn decibels(volume: f32) -> f32 {
    match volume {
        v if v <= 0.0 => -144.0,
        v => (v.min(1.0) - 1.0) * 30.0,
    }
}

/// The title as iTunes tells it.
fn dmap(track: &Track) -> Vec<u8> {
    let item = |code: &[u8; 4], bytes: &[u8]| {
        let mut all = code.to_vec();
        all.extend((bytes.len() as u32).to_be_bytes());
        all.extend(bytes);
        all
    };
    let mut inside = item(b"minm", track.title.as_bytes());
    inside.extend(item(b"asar", track.artist.as_bytes()));
    inside.extend(item(b"asal", track.album.as_bytes()));
    item(b"mlit", &inside)
}

struct Session<'a> {
    rtsp: Rtsp,
    wants: Wants,
    sources: Sources,
    teller: Teller<'a>,
    audio: UdpSocket,
    control: UdpSocket,
    clock: Clock,
    ssrc: [u8; 4],
    /// The time of the first frame, as RTP counts.
    base: u32,
    seq: u16,
    /// Frames sent since the beginning.
    sent: u64,
    history: VecDeque<(u16, Vec<u8>)>,
    /// When frame number such was due: from here on the sound flows at its own pace.
    epoch: Option<(Instant, u64)>,
    /// The next packet is the first after a silence.
    first: bool,
    feed: Option<Feed>,
    left: VecDeque<Frame>,
    /// The track was sent to its end then, and what follows joins it.
    ended: Option<Instant>,
    /// The track on the speaker, and where it goes on from.
    held: Option<(Arc<Track>, f64)>,
    /// The frame the track began with, and the position that was.
    origin: (u64, f64),
    wanted: bool,
    synced: Instant,
    told: Instant,
    alive: Instant,
}

impl Session<'_> {
    fn run(&mut self, orders: &Receiver<Order>) -> Result<(), String> {
        loop {
            let Some(wishes) = Wishes::take(orders) else {
                return Ok(());
            };
            self.obey(wishes)?;
            self.send_again();
            self.flow()?;
            if self.alive.elapsed() >= ALIVE {
                self.alive = Instant::now();
                self.rtsp.ask("OPTIONS", &[], &[])?;
            }
            std::thread::sleep(TICK);
        }
    }

    fn obey(&mut self, wishes: Wishes) -> Result<(), String> {
        if let Some(volume) = wishes.volume {
            self.set_volume(volume)?;
        }
        if let Some(play) = wishes.play {
            self.wanted = play;
        }
        if let Some(load) = wishes.load {
            // What comes after an end joins it, without a silence.
            if self.ended.is_none() {
                self.flush()?;
            }
            self.held = Some(load);
        } else if let Some(at) = wishes.seek
            && self.held.is_some()
        {
            self.flush()?;
            if let Some(held) = &mut self.held {
                held.1 = at;
            }
        }
        if !self.wanted && self.feed.is_some() {
            let at = self.heard();
            self.flush()?;
            if let Some(held) = &mut self.held {
                held.1 = at;
            }
            self.teller.tell(Event::Position(at));
            self.teller.tell(Event::Playing(false));
        }
        if self.wanted
            && self.feed.is_none()
            && let Some((track, at)) = self.held.clone()
        {
            self.feed = Some(Feed::open(self.sources.clone(), track.clone(), at)?);
            self.ended = None;
            self.origin = (self.sent + self.left.len() as u64, at);
            self.teller.tell(Event::Position(at));
            self.teller.tell(Event::Playing(true));
            self.show(&track)?;
        }
        Ok(())
    }

    fn rtp(&self, frame: u64) -> u32 {
        self.base.wrapping_add(frame as u32)
    }

    fn place(&self) -> String {
        format!("seq={};rtptime={}", self.seq, self.rtp(self.sent))
    }

    /// Silence at once: the speaker forgets what it has and did not play.
    fn flush(&mut self) -> Result<(), String> {
        (self.feed, self.ended) = (None, None);
        self.left.clear();
        if self.epoch.take().is_some() {
            let place = [("RTP-Info", self.place())];
            self.rtsp.ask("FLUSH", &place, &[])?;
            self.first = true;
        }
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) -> Result<(), String> {
        let text = format!("volume: {:.6}\r\n", decibels(volume));
        let kind = [("Content-Type", "text/parameters".to_string())];
        self.rtsp.ask("SET_PARAMETER", &kind, text.as_bytes())?;
        Ok(())
    }

    /// Tells what plays, to the speakers with a screen.
    fn show(&mut self, track: &Track) -> Result<(), String> {
        let [title, cover, progress] = self.wants.shows;
        let at = self.rtp(self.origin.0);
        let mut tell = |kind: &str, body: &[u8]| {
            let headers = [
                ("Content-Type", kind.to_string()),
                ("RTP-Info", format!("rtptime={at}")),
            ];
            self.rtsp.ask("SET_PARAMETER", &headers, body).map(drop)
        };
        if title {
            tell("application/x-dmap-tagged", &dmap(track))?;
        }
        if cover
            && let Some(raw) = self.sources.cover(&track.id)
            && let Some(image) = encode_cover(&raw, COVER)
        {
            tell("image/jpeg", &image)?;
        }
        if progress {
            let frames = |s: f64| (s * f64::from(RATE)) as u32;
            let from = at.wrapping_sub(frames(self.origin.1));
            let to = from.wrapping_add(frames(track.seconds));
            let text = format!("progress: {from}/{at}/{to}\r\n");
            tell("text/parameters", text.as_bytes())?;
        }
        Ok(())
    }

    /// The frame that is due now, by the clock.
    fn due(&self) -> u64 {
        self.epoch.map_or(self.sent, |(start, frame)| {
            frame + (start.elapsed().as_secs_f64() * f64::from(RATE)) as u64
        })
    }

    /// The position of what comes out of the speaker now.
    fn heard(&self) -> f64 {
        let frame = self.due().min(self.sent).saturating_sub(LATENCY);
        self.origin.1 + frame.saturating_sub(self.origin.0) as f64 / f64::from(RATE)
    }

    /// Sends what is due.
    fn flow(&mut self) -> Result<(), String> {
        let mut over = false;
        while let Some(feed) = &self.feed
            && self.left.len() < PACKET * 32
        {
            match feed.0.try_recv() {
                Ok(Ok(frames)) => self.left.extend(frames),
                Ok(Err(why)) => {
                    self.held = None;
                    self.flush()?;
                    self.teller.tell(Event::Failed(why));
                    return Ok(());
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    over = true;
                    break;
                }
            }
        }
        // The last few frames wait a moment for the next track, and go alone if there is none.
        let alone = self.ended.is_some_and(|t| t.elapsed().as_millis() > 500);
        if alone && !self.left.is_empty() {
            let whole = self.left.len().next_multiple_of(PACKET);
            self.left.resize(whole, [0; 2]);
        }
        // Also when the music came too late, as from a slow server: it goes on from now.
        let late = self.due() > self.sent + LATENCY * 3 / 4;
        if self.left.len() >= PACKET && (self.epoch.is_none() || late) {
            self.epoch = Some((Instant::now(), self.sent));
            self.sync();
        }
        let due = self.due();
        while self.left.len() >= PACKET && self.sent <= due {
            let frames: Vec<Frame> = self.left.drain(..PACKET).collect();
            self.send(&frames);
        }
        if over && self.left.len() < PACKET {
            (self.feed, self.held) = (None, None);
            self.ended = Some(Instant::now());
            self.teller.tell(Event::Finished);
            return Ok(());
        }
        // Nothing followed the end, and all of it was heard.
        if self.ended.is_some() && self.due() > self.sent + LATENCY + u64::from(RATE) {
            (self.ended, self.epoch, self.first) = (None, None, true);
        }
        if self.epoch.is_some() && self.synced.elapsed() >= SYNC {
            self.sync();
        }
        // Often at first, while what is heard is still behind what was sent.
        let young = self.sent < self.origin.0 + LATENCY * 5 / 4;
        let pause = Duration::from_millis(if young { 200 } else { 1000 });
        if self.feed.is_some() && self.told.elapsed() >= pause {
            self.told = Instant::now();
            self.teller.tell(Event::Position(self.heard()));
        }
        Ok(())
    }

    fn send(&mut self, frames: &[Frame]) {
        let mut packet = vec![0x80, if self.first { 0xe0 } else { 0x60 }];
        packet.extend(self.seq.to_be_bytes());
        packet.extend(self.rtp(self.sent).to_be_bytes());
        packet.extend(self.ssrc);
        packet.extend(alac(frames));
        // A lost packet is asked for again.
        let _ = self.audio.send(&packet);
        self.history.push_back((self.seq, packet));
        if self.history.len() > KEEP {
            self.history.pop_front();
        }
        self.first = false;
        self.seq = self.seq.wrapping_add(1);
        self.sent += frames.len() as u64;
    }

    /// Says which frame is heard at this moment.
    fn sync(&mut self) {
        self.synced = Instant::now();
        let now = self.rtp(self.due());
        let mut packet = vec![if self.first { 0x90 } else { 0x80 }, 0xd4, 0, 7];
        packet.extend(now.wrapping_sub(LATENCY as u32).to_be_bytes());
        packet.extend(self.clock.now().to_be_bytes());
        packet.extend(now.to_be_bytes());
        let _ = self.control.send(&packet);
    }

    /// Sends the packets that the speaker says it did not get.
    fn send_again(&mut self) {
        let mut question = [0; 64];
        while let Ok(n) = self.control.recv(&mut question) {
            if n < 8 || question[1] & 0x7f != 0x55 {
                continue;
            }
            let first = u16::from_be_bytes([question[4], question[5]]);
            let count = u16::from_be_bytes([question[6], question[7]]);
            for (seq, packet) in &self.history {
                if seq.wrapping_sub(first) < count {
                    let mut again = vec![0x80, 0xd6, 0, 1];
                    again.extend(packet);
                    let _ = self.control.send(&again);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "airplay_tests.rs"]
mod tests;
