use super::*;
use crate::cast::{Cast, Device, Note, Way};
use crate::cast_media::tests::server;
use crate::decode::tests::{noise, temp, write_wav};
use crate::source::TrackId;
use std::net::TcpListener;
use std::sync::Mutex;

/// What the speaker was told, and the frames it got, in the order of the packets.
#[derive(Default)]
struct Heard {
    asked: Vec<(String, String)>,
    sound: Vec<Frame>,
    packets: usize,
    synced: usize,
    times: usize,
}

/// Undoes [`alac`] with the decoder of symphonia, which knows nothing of it.
struct Unpacker(Box<dyn symphonia::core::codecs::audio::AudioDecoder>);

impl Unpacker {
    fn new() -> Unpacker {
        use symphonia::core::codecs::audio::{
            AudioCodecParameters, AudioDecoderOptions, well_known::CODEC_ID_ALAC,
        };
        let mut cookie = (PACKET as u32).to_be_bytes().to_vec();
        cookie.extend([0, 16, 40, 10, 14, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        cookie.extend(RATE.to_be_bytes());
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_ALAC)
            .with_sample_rate(RATE)
            .with_extra_data(cookie.into_boxed_slice());
        let options = AudioDecoderOptions::default();
        let codecs = symphonia::default::get_codecs();
        Unpacker(codecs.make_audio_decoder(&params, &options).unwrap())
    }

    fn unpack(&mut self, packet: &[u8]) -> Vec<Frame> {
        let packet = symphonia::core::packet::Packet::new(
            0,
            symphonia::core::units::Timestamp::new(0),
            symphonia::core::units::Duration::new(PACKET as u64),
            packet.to_vec(),
        );
        let decoded = self.0.decode(&packet).unwrap();
        let mut all: Vec<i16> = Vec::new();
        decoded.copy_to_vec_interleaved(&mut all);
        all.as_chunks::<2>().0.to_vec()
    }
}

/// A speaker on this PC, which answers as shairport-sync does.
fn speaker(status: u16) -> (SocketAddr, Arc<Mutex<Heard>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let shared = Arc::new(Mutex::new(Heard::default()));
    let s = shared.clone();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        obey(stream, status, &s);
    });
    (address, shared)
}

fn listen(audio: &UdpSocket, heard: &Mutex<Heard>) {
    let mut unpacker = Unpacker::new();
    let mut packet = [0; 2048];
    while let Ok(n) = audio.recv(&mut packet) {
        let frames = unpacker.unpack(&packet[12..n]);
        let mut heard = heard.lock().unwrap();
        heard.packets += 1;
        heard.sound.extend(frames);
    }
}

fn keep_time(control: &UdpSocket, heard: &Mutex<Heard>) {
    let mut packet = [0; 2048];
    while let Ok(n) = control.recv(&mut packet) {
        assert!(n == 20 && packet[1] == 0xd4);
        let at = |i: usize| u32::from_be_bytes(packet[i..i + 4].try_into().unwrap());
        assert_eq!(at(16).wrapping_sub(at(4)), LATENCY as u32);
        heard.lock().unwrap().synced += 1;
    }
}

/// Asks the sender for the time, as a speaker does before any sound.
fn ask_time(timing: &UdpSocket, port: &str) {
    let mut question = [0; 32];
    question[..4].copy_from_slice(&[0x80, 0xd2, 0, 7]);
    question[24..].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let to = ("127.0.0.1", port.parse().unwrap());
    timing.send_to(&question, to).unwrap();
    let mut answer = [0; 64];
    assert_eq!(timing.recv(&mut answer).unwrap(), 32);
    assert_eq!(answer[1], 0xd3);
    assert_eq!(answer[8..16], question[24..]);
    assert!(answer[16..24] <= answer[24..32] && answer[16] != 0);
}

fn obey(mut stream: TcpStream, status: u16, shared: &Arc<Mutex<Heard>>) {
    let sockets = [(); 3].map(|()| UdpSocket::bind("127.0.0.1:0").unwrap());
    let ports = [0, 1, 2].map(|i: usize| sockets[i].local_addr().unwrap().port());
    let [audio, control, timing] = sockets;
    let heard = shared.clone();
    std::thread::spawn(move || listen(&audio, &heard));
    let heard = shared.clone();
    std::thread::spawn(move || keep_time(&control, &heard));
    let mut bytes = Vec::new();
    let mut part = [0; 4096];
    loop {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let end = text.find("\r\n\r\n");
        let header = |name: &str| {
            (text.lines().filter_map(|l| l.split_once(": ")))
                .find(|l| l.0 == name)
                .map(|l| l.1.to_string())
        };
        let length = header("Content-Length").map_or(0, |l| l.parse().unwrap());
        let Some(body) = end.map(|e| e + 4).filter(|b| bytes.len() >= b + length) else {
            match stream.read(&mut part) {
                Ok(n) if n > 0 => bytes.extend_from_slice(&part[..n]),
                _ => return,
            }
            continue;
        };
        let said = String::from_utf8_lossy(&bytes[body..body + length]).into_owned();
        bytes.drain(..body + length);
        let method = text.split(' ').next().unwrap().to_string();
        let mut extra = String::new();
        if method == "SETUP" {
            extra = format!(
                "Transport: RTP/AVP/UDP;unicast;mode=record;server_port={};control_port={};\
                 timing_port={}\r\nSession: 1\r\n",
                ports[0], ports[1], ports[2]
            );
            let transport = header("Transport").unwrap();
            ask_time(&timing, transport.rsplit_once("timing_port=").unwrap().1);
            shared.lock().unwrap().times += 1;
        }
        let status = if method == "ANNOUNCE" { status } else { 200 };
        shared.lock().unwrap().asked.push((method, said));
        let cseq = header("CSeq").unwrap();
        let answer = format!("RTSP/1.0 {status} OK\r\nCSeq: {cseq}\r\n{extra}\r\n");
        stream.write_all(answer.as_bytes()).unwrap();
    }
}

fn device(address: SocketAddr) -> Device {
    Device {
        id: "airplay:1".into(),
        name: "Quarto".into(),
        model: "Teste".into(),
        address,
        way: Way::AirPlay(Wants {
            shows: [true, false, true],
            ..Wants::default()
        }),
    }
}

fn wav(name: &str, frames: usize, seed: usize) -> (Arc<Track>, Vec<Frame>) {
    let path = temp(name);
    let all = noise((frames + seed) * 2, 16);
    let samples = &all[seed * 2..];
    write_wav(&path, samples, RATE, 2, 16);
    let track = Track {
        id: TrackId::local(&path),
        title: name.into(),
        artist: "Artista".into(),
        codec: "WAV".into(),
        rate: RATE,
        bits: Some(16),
        seconds: frames as f64 / f64::from(RATE),
        ..Default::default()
    };
    let frames = samples.as_chunks::<2>().0.iter();
    (
        Arc::new(track),
        frames.map(|f| f.map(|s| (s >> 16) as i16)).collect(),
    )
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "not seen: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn two_tracks_arrive_bit_for_bit_and_joined() {
    let (address, shared) = speaker(200);
    // Neither is a whole number of packets long.
    let (one, first) = wav("airplay-1.wav", 30_000, 0);
    let (two, second) = wav("airplay-2.wav", 20_001, 7);
    let cast = Cast::connect(device(address), server(), 1.0, || {});
    cast.load(one, 0.0);
    cast.play();
    until("the end of the first", || {
        cast.update().contains(&Note::Finished)
    });
    cast.load(two, 0.0);
    cast.play();
    let all = first.len() + second.len();
    until("all of the sound", || {
        shared.lock().unwrap().sound.len() >= all
    });
    let heard = shared.lock().unwrap();
    let sound = [first, second].concat();
    assert!(heard.sound[..all] == sound, "the sound changed on the way");
    assert!(heard.synced > 0 && heard.times == 1);
    let volume = heard.asked.iter().find(|a| a.1.starts_with("volume"));
    assert_eq!(volume.unwrap().1, "volume: -21.000000\r\n");
    assert!(heard.asked.iter().any(|a| a.1.contains("airplay-1.wav")));
    assert!(heard.asked.iter().any(|a| a.1.starts_with("progress: ")));
    assert!(heard.asked.iter().all(|a| a.0 != "FLUSH"));
    drop(heard);
    cast.update();
    assert!((cast.volume() - VOLUME).abs() < 1e-6);
    drop(cast);
    until("the goodbye", || {
        (shared.lock().unwrap().asked.last()).is_some_and(|a| a.0 == "TEARDOWN")
    });
}

#[test]
fn a_pause_silences_it_and_the_music_goes_on_from_there() {
    let (address, shared) = speaker(200);
    let (one, _) = wav("airplay-3.wav", RATE as usize * 8, 0);
    let cast = Cast::connect(device(address), server(), 1.0, || {});
    cast.load(one, 3.0);
    cast.play();
    until("sound", || shared.lock().unwrap().packets > 10);
    cast.pause();
    until("the silence", || {
        (shared.lock().unwrap().asked.last()).is_some_and(|a| a.0 == "FLUSH")
    });
    std::thread::sleep(Duration::from_millis(100));
    cast.update();
    // Nothing was heard yet, as the speaker keeps two seconds.
    assert!(!cast.playing() && (cast.position() - 3.0).abs() < 0.05);
    let before = shared.lock().unwrap().packets;
    cast.play();
    until("sound again", || {
        shared.lock().unwrap().packets > before + 10
    });
}

#[test]
fn a_speaker_that_wants_more_is_told_to_the_listener() {
    for (status, word) in [(403, "AirPlay 2"), (401, "senha"), (453, "outro aparelho")] {
        let (address, _) = speaker(status);
        let cast = Cast::connect(device(address), server(), 1.0, || {});
        let mut told = Vec::new();
        until("the refusal", || {
            told.extend(cast.update());
            !told.is_empty()
        });
        assert!(
            matches!(&told[..], [Note::Refused(text)] if text.contains(word)),
            "{told:?}"
        );
    }
}

#[test]
fn what_a_speaker_wants_is_read_from_its_record() {
    let read = |pairs: &[(&str, &str)]| {
        let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        Wants::read(&pairs.collect())
    };
    let plain = read(&[("et", "0,1"), ("md", "0,1,2"), ("pw", "false")]);
    assert!(!plain.password && !plain.sealed && plain.shows == [true; 3]);
    assert!(read(&[("et", "1,3")]).sealed && read(&[("pw", "true")]).password);
    assert_eq!(read(&[]), Wants::default());
    assert_eq!([0.0, 1.0, 0.5].map(decibels), [-144.0, 0.0, -15.0]);
}

#[test]
fn other_rates_and_one_channel_become_what_the_speaker_takes() {
    let path = temp("airplay-mono.wav");
    write_wav(&path, &noise(96_000, 24), 96_000, 1, 24);
    let track = Arc::new(Track {
        id: TrackId::local(&path),
        ..Default::default()
    });
    let feed = Feed::open(server().sources(), track, 0.0).unwrap();
    let frames: Vec<Frame> = feed.0.iter().flat_map(|f| f.unwrap()).collect();
    assert_eq!(frames.len(), 44_100);
    let apart = |f: &Frame| (i32::from(f[0]) - i32::from(f[1])).abs();
    assert!(frames.iter().all(|f| apart(f) <= 2));
}
