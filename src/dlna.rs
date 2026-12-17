//! Plays on DLNA devices, such as receivers, network players and TVs: they are found with SSDP and
//! given orders with SOAP over plain HTTP. They fetch the music from [`crate::cast_media`], as a
//! Cast speaker does, and are asked now and then where they are.

use crate::cast::{Device, Event, Order, Teller, Way, Wishes, sockets};
use crate::cast_media::{DLNA, Fit, Kinds, MediaServer, Served, is_private};
use crate::library::Track;

use crate::web;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const SSDP: (&str, u16) = ("239.255.255.250", 1900);
const RENDERER: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
const TICK: Duration = Duration::from_millis(100);
/// How often the device is asked where it is.
const ASK: Duration = Duration::from_secs(1);
/// A device that was told to play and does not begin in this long cannot play the track.
const BEGIN: Duration = Duration::from_secs(20);
/// Questions without an answer, one after the other, after which the device is gone.
const SILENCE: u32 = 5;
/// Stopped with more than this left, in seconds, the music did not end: someone stopped it there.
const LEFT: f64 = 8.0;

/// Where a service of a device takes its orders, and the kind it says it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Service {
    url: String,
    kind: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Services {
    transport: Service,
    volume: Option<Service>,
    /// Where the steps of the volume are described.
    steps: Option<String>,
    manager: Option<Service>,
}

/// Asks every network which devices are there, and each one that answers what it is.
pub fn discover(wait: Duration) -> Vec<Device> {
    let question = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: {}:{}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\n\
         ST: {RENDERER}\r\n\r\n",
        SSDP.0, SSDP.1
    );
    let sockets = sockets();
    let (start, mut asked) = (Instant::now(), 0);
    let mut places: HashMap<String, SocketAddr> = HashMap::new();
    let mut buffer = [0; 4096];
    while start.elapsed() < wait {
        // Twice, as a question on the network may be lost.
        if asked < 2 && start.elapsed() >= wait / 3 * asked {
            asked += 1;
            for socket in &sockets {
                let _ = socket.send_to(question.as_bytes(), SSDP);
            }
        }
        for socket in &sockets {
            while let Ok((n, from)) = socket.recv_from(&mut buffer) {
                if let Some(place) = location(&buffer[..n], from.ip()) {
                    places.insert(place, from);
                }
            }
        }
    }
    let mut found: Vec<Device> = Vec::new();
    for (place, from) in places {
        let answer = web::request("GET", &place, &[], None, 3);
        if let Some((200, text)) = answer
            && let Some(device) = describe(&String::from_utf8_lossy(&text), &place, from)
            && !found.iter().any(|f| f.id == device.id)
        {
            found.push(device);
        }
    }
    found
}

/// The address of the description in an answer. Only one on the device that answered is read.
fn location(answer: &[u8], from: IpAddr) -> Option<String> {
    let text = String::from_utf8_lossy(answer);
    let place = (text.lines().filter_map(|l| l.split_once(':')))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.trim().to_string())?;
    let host = host_of(&place)?;
    (host.ip() == from && is_private(from)).then_some(place)
}

/// The host of a plain address, which must be a number.
fn host_of(address: &str) -> Option<SocketAddr> {
    let rest = address.strip_prefix("http://")?;
    let host = rest.split(['/', '?']).next()?;
    (host.parse().ok()).or_else(|| Some(SocketAddr::new(host.parse().ok()?, 80)))
}

/// The elements with a name, whatever the prefix it has: what is between its two ends.
fn elements<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let (mut all, mut open) = (Vec::new(), None);
    for (at, _) in xml.match_indices('<') {
        let inside = &xml[at + 1..];
        let Some(end) = inside.find('>') else { break };
        let tag = &inside[..end];
        let (closes, tag) = match tag.strip_prefix('/') {
            Some(tag) => (true, tag),
            None => (false, tag),
        };
        let word = tag.split([' ', '\t', '\r', '\n', '/']).next().unwrap_or("");
        if word.rsplit(':').next() != Some(name) {
            continue;
        }
        match (closes, open) {
            (true, Some(start)) => {
                all.push(&xml[start..at]);
                open = None;
            }
            (false, None) if tag.ends_with('/') => all.push(""),
            (false, None) => open = Some(at + end + 2),
            _ => {}
        }
    }
    all
}

/// `&amp;` last, so that an escaped text inside another is undone only once.
fn unescape(text: &str) -> String {
    let marks = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ];
    (marks.iter()).fold(text.to_string(), |t, (from, to)| t.replace(from, to))
}

/// The text of the first element with a name.
fn element(xml: &str, name: &str) -> Option<String> {
    let text = elements(xml, name).into_iter().next()?;
    Some(unescape(text.trim()))
}

/// `path` as the description at `base` means it.
fn absolute(base: &str, path: &str) -> String {
    if path.starts_with("http://") {
        return path.into();
    }
    let root = (base.get(7..).and_then(|rest| rest.find('/'))).map_or(base, |i| &base[..7 + i]);
    match path.starts_with('/') {
        true => format!("{root}{path}"),
        false => format!("{root}/{path}"),
    }
}

/// The device a description tells of, when music can be sent to it.
pub fn describe(xml: &str, place: &str, from: SocketAddr) -> Option<Device> {
    let base = element(xml, "URLBase").filter(|b| host_of(b).is_some());
    let base = base.unwrap_or_else(|| place.into());
    let mut services = Services::default();
    for service in elements(xml, "service") {
        let kind = element(service, "serviceType")?;
        let found = Service {
            url: absolute(&base, &element(service, "controlURL")?),
            kind: kind.clone(),
        };
        // A description never sends the orders to another device.
        if host_of(&found.url).is_none_or(|h| h.ip() != from.ip()) {
            continue;
        }
        if kind.contains(":AVTransport:") {
            services.transport = found;
        } else if kind.contains(":RenderingControl:") {
            services.volume = Some(found);
            services.steps = element(service, "SCPDURL")
                .map(|u| absolute(&base, &u))
                .filter(|u| host_of(u).is_some_and(|h| h.ip() == from.ip()));
        } else if kind.contains(":ConnectionManager:") {
            services.manager = Some(found);
        }
    }
    if services.transport.url.is_empty() {
        return None;
    }
    let maker = element(xml, "manufacturer").unwrap_or_default();
    let model = element(xml, "modelName").unwrap_or_default();
    Some(Device {
        id: element(xml, "UDN").unwrap_or_else(|| place.into()),
        name: element(xml, "friendlyName").unwrap_or_else(|| from.ip().to_string()),
        model: if model.is_empty() { maker } else { model },
        address: from,
        way: Way::Dlna(services),
    })
}

enum Trouble {
    Silent,
    /// The number of the error, as UPnP has them.
    Refused(String),
}

fn escape(text: &str) -> String {
    (text.chars().filter(|c| !c.is_control()))
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '"' => "&quot;".into(),
            c => c.to_string(),
        })
        .collect()
}

/// Gives a service an order, and returns its answer.
fn call(service: &Service, action: &str, values: &[(&str, &str)]) -> Result<String, Trouble> {
    let kind = &service.kind;
    let inside: String = (values.iter())
        .map(|(name, value)| format!("<{name}>{}</{name}>", escape(value)))
        .collect();
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"{kind}\">{inside}</u:{action}></s:Body></s:Envelope>"
    );
    let order = format!("\"{kind}#{action}\"");
    let headers = [
        ("Content-Type", "text/xml; charset=\"utf-8\""),
        ("SOAPACTION", order.as_str()),
    ];
    match web::request("POST", &service.url, &headers, Some(body.as_bytes()), 8) {
        Some((200, text)) => Ok(String::from_utf8_lossy(&text).into_owned()),
        Some((status, text)) => {
            let text = String::from_utf8_lossy(&text);
            let code = element(&text, "errorCode").unwrap_or_else(|| status.to_string());
            Err(Trouble::Refused(code))
        }
        None => Err(Trouble::Silent),
    }
}

/// What the device says it plays. WAV is what everything else becomes.
fn fit(sink: &str) -> Fit {
    let has = |types: &[&str]| {
        (sink.to_ascii_lowercase().split(','))
            .filter_map(|p| p.split(':').nth(2).map(str::to_string))
            .any(|t| t == "*" || t == "audio/*" || types.contains(&t.as_str()))
    };
    let kinds = [
        ("flac", &["audio/flac", "audio/x-flac"][..]),
        ("wav", &["audio/wav", "audio/x-wav", "audio/wave"]),
        ("mp3", &["audio/mpeg", "audio/mp3", "audio/x-mp3"]),
        ("mp4", &["audio/mp4", "audio/m4a", "audio/x-m4a"]),
        ("aac", &["audio/aac", "audio/x-aac", "audio/vnd.dlna.adts"]),
        ("ogg", &["audio/ogg", "application/ogg", "audio/x-ogg"]),
        ("opus", &["audio/opus"]),
    ];
    let names: Vec<&str> = (kinds.iter().filter(|k| has(k.1))).map(|k| k.0).collect();
    Fit {
        // One that says nothing is given the two that almost all of them play.
        plays: Kinds::parse(&if names.is_empty() {
            "flac,mp3".to_string()
        } else {
            names.join(",")
        }),
        rate: 192_000,
        bits: 24,
        sixteen: false,
        cover: true,
    }
}

/// `H:MM:SS`, as these devices tell the time.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `None` for the `NOT_IMPLEMENTED` of a device that does not know.
fn seconds(text: &str) -> Option<f64> {
    let mut all = 0.0;
    for part in text.split(':') {
        all = all * 60.0 + part.trim().parse::<f64>().ok().filter(|p| *p >= 0.0)?;
    }
    Some(all)
}

/// The track as the device shows it.
fn about(track: &Track, served: &Served, base: &str) -> String {
    let mut inside = format!("<dc:title>{}</dc:title>", escape(&track.title));
    if !track.artist.is_empty() {
        let artist = escape(&track.artist);
        inside += &format!("<dc:creator>{artist}</dc:creator><upnp:artist>{artist}</upnp:artist>");
    }
    if !track.album.is_empty() {
        inside += &format!("<upnp:album>{}</upnp:album>", escape(&track.album));
    }
    if let Some(cover) = &served.cover {
        inside += &format!("<upnp:albumArtURI>{base}{cover}</upnp:albumArtURI>");
    }
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"1\" parentID=\"0\" restricted=\"1\">{inside}\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:{}:{DLNA}\" duration=\"{}\">{base}{}</res>\
         </item></DIDL-Lite>",
        served.kind,
        clock(track.seconds),
        served.audio
    )
}

/// Until the orders end, which is `Ok`, or the device is lost, which says why.
pub fn play(
    services: &Services,
    address: SocketAddr,
    media: Arc<MediaServer>,
    orders: &Receiver<Order>,
    teller: Teller,
) -> Result<(), String> {
    // Nothing is sent: this only says by which address the device reaches this one.
    let local = (UdpSocket::bind("0.0.0.0:0"))
        .and_then(|s| s.connect(address).and_then(|()| s.local_addr()))
        .map_err(|e| format!("no way to the device: {e}"))?;
    let sink = (services.manager.as_ref())
        .and_then(|m| call(m, "GetProtocolInfo", &[]).ok())
        .and_then(|text| element(&text, "Sink"))
        .unwrap_or_default();
    let mut session = Session {
        services,
        host: SocketAddr::new(local.ip(), media.port()),
        fit: fit(&sink),
        most: loudest(services),
        media,
        teller,
        wanted: false,
        loaded: None,
        began: false,
        since: Instant::now(),
        seek: None,
        at: 0.0,
        silent: 0,
    };
    session.state().map_err(|_| "no answer")?;
    teller.tell(Event::Connected);
    session.hear_volume();
    let done = session.run(orders);
    // Also when another device was chosen: the music must not go on here by itself.
    let _ = session.order("Stop", &[]);
    done
}

/// The highest step of the volume, which is 100 on most devices.
fn loudest(services: &Services) -> f32 {
    let text = (services.steps.as_ref())
        .and_then(|url| web::request("GET", url, &[], None, 3))
        .filter(|a| a.0 == 200)
        .map(|a| String::from_utf8_lossy(&a.1).into_owned())
        .unwrap_or_default();
    (elements(&text, "stateVariable").into_iter())
        .find(|v| element(v, "name").as_deref() == Some("Volume"))
        .and_then(|v| element(v, "maximum")?.parse().ok())
        .filter(|m| (1.0..=10_000.0).contains(m))
        .unwrap_or(100.0)
}

struct Session<'a> {
    services: &'a Services,
    host: SocketAddr,
    fit: Fit,
    most: f32,
    media: Arc<MediaServer>,
    teller: Teller<'a>,
    wanted: bool,
    /// How long the track on the device is.
    loaded: Option<f64>,
    /// The device was seen playing the track.
    began: bool,
    /// When the track was given to the device, or told to play.
    since: Instant,
    /// Where to go once the music plays: most devices refuse it before.
    seek: Option<f64>,
    at: f64,
    silent: u32,
}

impl Session<'_> {
    fn order(&self, action: &str, values: &[(&str, &str)]) -> Result<String, Trouble> {
        let mut all = vec![("InstanceID", "0")];
        all.extend(values);
        call(&self.services.transport, action, &all)
    }

    fn state(&self) -> Result<String, Trouble> {
        let text = self.order("GetTransportInfo", &[])?;
        Ok(element(&text, "CurrentTransportState").unwrap_or_default())
    }

    fn hear_volume(&self) {
        let Some(service) = &self.services.volume else {
            return;
        };
        let values = [("InstanceID", "0"), ("Channel", "Master")];
        let heard = call(service, "GetVolume", &values).ok();
        let heard = heard.and_then(|t| element(&t, "CurrentVolume")?.parse::<f32>().ok());
        if let Some(volume) = heard {
            let volume = (volume / self.most).clamp(0.0, 1.0);
            self.teller.tell(Event::Volume(volume));
        }
    }

    fn set_volume(&self, volume: f32) {
        if let Some(service) = &self.services.volume {
            let step = (volume * self.most).round().clamp(0.0, self.most);
            let values = [
                ("InstanceID", "0"),
                ("Channel", "Master"),
                ("DesiredVolume", &step.to_string()),
            ];
            let _ = call(service, "SetVolume", &values);
        }
    }

    fn run(&mut self, orders: &Receiver<Order>) -> Result<(), String> {
        let mut asked = Instant::now();
        let mut turns = 0u32;
        loop {
            let Some(wishes) = Wishes::take(orders) else {
                return Ok(());
            };
            self.obey(wishes);
            if asked.elapsed() >= ASK {
                asked = Instant::now();
                self.follow()?;
                turns += 1;
                // The volume may be changed on the device too.
                if turns.is_multiple_of(5) {
                    self.hear_volume();
                }
            }
            std::thread::sleep(TICK);
        }
    }

    fn obey(&mut self, wishes: Wishes) {
        if let Some(play) = wishes.play {
            self.wanted = play;
        }
        if let Some(volume) = wishes.volume {
            self.set_volume(volume);
        }
        if let Some((track, at)) = wishes.load {
            if let Err(why) = self.load(&track, at) {
                self.loaded = None;
                self.teller.tell(Event::Failed(why));
            }
            return;
        }
        if let Some(at) = wishes.seek {
            self.at = at;
            self.seek = Some(at);
            if self.began {
                self.jump();
            }
        }
        if wishes.play.is_some() && self.loaded.is_some() {
            if self.wanted {
                self.start();
            } else if self.order("Pause", &[]).is_err() {
                // Some cannot pause: they stop, and begin again from there.
                let _ = self.order("Stop", &[]);
                (self.seek, self.began) = (Some(self.at), false);
            }
        }
    }

    fn start(&mut self) {
        self.since = Instant::now();
        let _ = self.order("Play", &[("Speed", "1")]);
    }

    fn jump(&mut self) {
        if let Some(at) = self.seek.take() {
            let _ = self.order("Seek", &[("Unit", "REL_TIME"), ("Target", &clock(at))]);
        }
    }

    fn load(&mut self, track: &Track, at: f64) -> Result<(), String> {
        let name = &track.title;
        let _ = self.order("Stop", &[]);
        let served = (self.media.offer(track, &self.fit)).map_err(|e| format!("“{name}”: {e}"))?;
        let base = format!("http://{}", self.host);
        let address = format!("{base}{}", served.audio);
        let values = [
            ("CurrentURI", address.as_str()),
            ("CurrentURIMetaData", &about(track, &served, &base)),
        ];
        self.order("SetAVTransportURI", &values).map_err(|e| {
            let why = match e {
                Trouble::Silent => "no answer".to_string(),
                Trouble::Refused(code) => format!("error {code}"),
            };
            crate::log::write(&format!("the DLNA device did not take a track: {why}"));
            "O aparelho não conseguiu tocar esta faixa.".to_string()
        })?;
        self.loaded = Some(track.seconds);
        (self.began, self.at) = (false, at);
        // The start needs no jump.
        self.seek = Some(at).filter(|at| *at >= 1.0);
        if self.wanted {
            self.start();
        }
        Ok(())
    }

    /// Asks the device where it is, and tells the player.
    fn follow(&mut self) -> Result<(), String> {
        let state = match self.state() {
            Ok(state) => state,
            Err(Trouble::Silent) => {
                self.silent += 1;
                return match self.silent {
                    SILENCE => Err("silent".into()),
                    _ => Ok(()),
                };
            }
            Err(Trouble::Refused(_)) => return Ok(()),
        };
        self.silent = 0;
        let Some(length) = self.loaded else {
            return Ok(());
        };
        match state.as_str() {
            "PLAYING" => {
                self.began = true;
                self.jump();
                let place = self.order("GetPositionInfo", &[]).ok();
                let at = place.and_then(|t| seconds(&element(&t, "RelTime")?));
                if let Some(at) = at {
                    self.at = at;
                    self.teller.tell(Event::Position(at));
                }
                self.teller.tell(Event::Playing(true));
            }
            "PAUSED_PLAYBACK" if self.began => {
                self.teller.tell(Event::Playing(false));
            }
            "STOPPED" | "NO_MEDIA_PRESENT" if self.began && self.wanted => {
                (self.loaded, self.began) = (None, false);
                // It is asked once a second: what was last heard may be a little before the end.
                self.teller
                    .tell(if length <= 0.0 || self.at + LEFT >= length {
                        Event::Finished
                    } else {
                        Event::Playing(false)
                    });
            }
            _ if self.wanted && !self.began && self.since.elapsed() > BEGIN => {
                self.loaded = None;
                self.teller.tell(Event::Failed(
                    "O aparelho não conseguiu tocar esta faixa.".into(),
                ));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast::{Cast, Note};
    use crate::cast_media::tests::{flac, server};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const DESCRIPTION: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0"><device>
<deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
<friendlyName>Sala &amp; Cozinha</friendlyName><manufacturer>Fabricante</manufacturer>
<modelName>R-1</modelName><UDN>uuid:1234</UDN><serviceList>
<service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
<SCPDURL>/rc.xml</SCPDURL><controlURL>/rc</controlURL></service>
<service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
<SCPDURL>av.xml</SCPDURL><controlURL>av</controlURL></service>
<service><serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType>
<SCPDURL>/cm.xml</SCPDURL><controlURL>/cm</controlURL></service>
</serviceList></device></root>"#;

    /// What the device was told, and what it says when asked.
    #[derive(Default)]
    struct Renderer {
        orders: Vec<(String, String)>,
        state: &'static str,
        at: f64,
    }

    /// A device on this PC, with the answers that real ones give.
    fn renderer() -> (SocketAddr, Arc<Mutex<Renderer>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Mutex::new(Renderer {
            state: "NO_MEDIA_PRESENT",
            ..Renderer::default()
        }));
        let s = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, s) = (stream.unwrap(), s.clone());
                std::thread::spawn(move || while answer(&mut stream, &s).is_some() {});
            }
        });
        (address, shared)
    }

    fn answer(stream: &mut std::net::TcpStream, shared: &Mutex<Renderer>) -> Option<()> {
        let mut bytes = Vec::new();
        let mut part = [0; 4096];
        let (head, length) = loop {
            let n = stream.read(&mut part).ok().filter(|n| *n > 0)?;
            bytes.extend_from_slice(&part[..n]);
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = (text[..end].lines())
                    .filter_map(|l| l.split_once(':'))
                    .find(|l| l.0.eq_ignore_ascii_case("content-length"))
                    .map_or(0, |l| l.1.trim().parse::<usize>().unwrap());
                if bytes.len() >= end + 4 + length {
                    break (text, end + 4);
                }
            }
        };
        let body = &head[length..];
        let action = (head.lines())
            .filter_map(|l| l.split_once(':'))
            .find(|l| l.0.eq_ignore_ascii_case("soapaction"))
            .and_then(|l| Some(l.1.trim().trim_matches('"').split_once('#')?.1.to_string()));
        let mut r = shared.lock().unwrap();
        let said = match action.as_deref() {
            None if head.starts_with("GET /rc.xml") => {
                "<stateVariable><name>Mute</name></stateVariable><stateVariable><name>Volume</name>\
                 <allowedValueRange><minimum>0</minimum><maximum>50</maximum></allowedValueRange>\
                 </stateVariable>"
                    .to_string()
            }
            None => DESCRIPTION.into(),
            Some("GetTransportInfo") => {
                format!("<CurrentTransportState>{}</CurrentTransportState>", r.state)
            }
            Some("GetPositionInfo") => format!("<RelTime>{}</RelTime>", clock(r.at)),
            Some("GetVolume") => "<CurrentVolume>10</CurrentVolume>".into(),
            Some("GetProtocolInfo") => {
                "<Source></Source><Sink>http-get:*:audio/flac:*,http-get:*:audio/mpeg:*</Sink>"
                    .into()
            }
            Some(action) => {
                match action {
                    "Play" => r.state = "PLAYING",
                    "Pause" => r.state = "PAUSED_PLAYBACK",
                    "Stop" => r.state = "STOPPED",
                    "Seek" => r.at = seconds(&element(body, "Target").unwrap()).unwrap(),
                    _ => {}
                }
                r.orders.push((action.into(), body.into()));
                String::new()
            }
        };
        drop(r);
        let text = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n{said}",
            said.len()
        );
        stream.write_all(text.as_bytes()).ok()
    }

    fn settle(cast: &Cast, what: &str, done: impl Fn(&[Note]) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        let mut notes = Vec::new();
        while !done(&notes) {
            notes.extend(cast.update());
            assert!(Instant::now() < until, "not seen: {what}; {notes:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_track_is_given_played_moved_and_ends() {
        let (address, shared) = renderer();
        let place = format!("http://{address}/desc.xml");
        let device = describe(DESCRIPTION, &place, address).unwrap();
        assert_eq!(
            (device.name.as_str(), device.about().as_str()),
            ("Sala & Cozinha", "DLNA, R-1")
        );
        let path = crate::decode::tests::temp("dlna.flac");
        std::fs::write(&path, b"fLaC").unwrap();
        let cast = Cast::connect(device, server(), 0.9, || {});
        cast.load(flac(&path, "Um & <dois>"), 60.0);
        cast.play();
        settle(&cast, "the jump", |_| {
            cast.playing() && shared.lock().unwrap().at == 60.0 && cast.position() >= 60.0
        });
        // Its own volume stays, whatever this one's is: 10 steps of 50.
        assert!((cast.volume() - 0.2).abs() < 1e-6, "{}", cast.volume());
        let told = |name: &str| {
            let orders = &shared.lock().unwrap().orders;
            (orders.iter().rev().find(|o| o.0 == name)).map(|o| o.1.clone())
        };
        let given = told("SetAVTransportURI").unwrap();
        let address = element(&given, "CurrentURI").unwrap();
        assert!(address.starts_with("http://127.0.0.1:") && address.ends_with("/audio.flac"));
        let about = element(&given, "CurrentURIMetaData").unwrap();
        assert_eq!(element(&about, "title").unwrap(), "Um & <dois>");
        assert!(about.contains("http-get:*:audio/flac:DLNA.ORG_OP=01"));
        assert_eq!(
            web::request("GET", &address, &[("Range", "bytes=1-2")], None, 5),
            Some((206, b"La".to_vec()))
        );

        cast.set_volume(0.5);
        settle(&cast, "the volume", |_| told("SetVolume").is_some());
        assert_eq!(
            element(&told("SetVolume").unwrap(), "DesiredVolume").unwrap(),
            "25"
        );
        cast.pause();
        settle(&cast, "the pause", |_| told("Pause").is_some());
        cast.play();
        shared.lock().unwrap().at = 199.0;
        settle(&cast, "the end coming", |_| cast.position() >= 199.0);
        shared.lock().unwrap().state = "STOPPED";
        settle(&cast, "the end", |notes| notes.contains(&Note::Finished));
        let before = shared.lock().unwrap().orders.len();
        drop(cast);
        let until = Instant::now() + Duration::from_secs(5);
        while shared.lock().unwrap().orders.len() == before {
            assert!(Instant::now() < until, "the device was not told to stop");
        }
    }

    #[test]
    fn answers_and_descriptions_never_lead_to_another_device() {
        let here: IpAddr = "192.168.0.9".parse().unwrap();
        let answer = b"HTTP/1.1 200 OK\r\nLocation: http://192.168.0.9:49152/d.xml\r\n\r\n";
        assert_eq!(
            location(answer, here).as_deref(),
            Some("http://192.168.0.9:49152/d.xml")
        );
        assert_eq!(location(answer, "192.168.0.10".parse().unwrap()), None);
        let outside = b"HTTP/1.1 200 OK\r\nLOCATION: http://8.8.8.8/d.xml\r\n\r\n";
        assert_eq!(location(outside, "8.8.8.8".parse().unwrap()), None);
        let from = SocketAddr::new(here, 1900);
        let moved = DESCRIPTION.replace(">av<", ">http://192.168.0.77/av<");
        assert!(describe(&moved, "http://192.168.0.9/d.xml", from).is_none());
    }

    #[test]
    fn what_a_device_plays_and_its_times_are_read() {
        assert_eq!(fit("").plays, Kinds::parse("flac,mp3"));
        let sink = "http-get:*:audio/mpeg:DLNA.ORG_PN=MP3,http-get:*:audio/L16;rate=44100:*,\
                    http-get:*:audio/x-wav:*";
        assert_eq!(fit(sink).plays, Kinds::parse("mp3,wav"));
        assert_eq!(
            fit("http-get:*:*:*").plays,
            Kinds::parse("flac,wav,mp3,mp4,aac,ogg,opus")
        );
        assert_eq!(clock(3725.9), "1:02:05");
        assert_eq!(seconds("0:03:20.500"), Some(200.5));
        assert_eq!(seconds("NOT_IMPLEMENTED"), None);
    }
}
