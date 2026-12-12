//! Draws the screens of the phone and presses their buttons. Nothing here makes a sound: the player
//! is never told to play.

use eframe::egui::{Event, Pos2, Rect, pos2, vec2};
use egui_kittest::{Harness, kittest::NodeT, kittest::Queryable};
use sixhz_screens::app::{App, Sheet, Tab};
use sixhz_screens::bridge::{self, Profile};
use sixhz_screens::client::Pc;
use sixhz_screens::eq::{Equalizer, Filter, Kind, Mode, Parametric};
use sixhz_screens::library::Track;
use sixhz_screens::link;
use sixhz_screens::output::DeviceInfo;
use sixhz_screens::outs::Rate;
use sixhz_screens::queue::SavedQueue;
use sixhz_screens::source::TrackId;
use sixhz_screens::store::{self, Settings};
use sixhz_screens::tuning::Number;
use sixhz_screens::usb;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What stands for Android is one for all the tests.
static ANDROID: Mutex<()> = Mutex::new(());

const OUTPUTS: &str = "2\t2\t48000\tSM-S911B\n\
    29\t8\t44100,48000\tFone Bluetooth de Nome Muito Comprido XM5\n\
    41\t22\t44100,96000\tUSB-Audio - FiiO K3\n";

struct Phone {
    h: Harness<'static, App>,
    size: [f32; 2],
    name: String,
    _one: MutexGuard<'static, ()>,
}

fn token(i: usize) -> String {
    format!("{:016x}", i + 1)
}

/// Music of the demo folder, with its covers, when there is one, and made up otherwise.
fn own_tracks(n: usize) -> Vec<Track> {
    let demo = std::env::var_os("SIXHZ_DEMO").map(PathBuf::from);
    let mut all: Vec<Track> = (demo.into_iter())
        .flat_map(|d| walkdir(&d))
        .filter_map(|p| sixhz_screens::library::read(&p).ok())
        .collect();
    let left = n.saturating_sub(all.len());
    all.extend((0..left).map(|i| made_up(i, format!("C:/Music/{i}.flac"))));
    all
}

fn walkdir(dir: &PathBuf) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            all.extend(walkdir(&path));
        } else if path.extension().is_some_and(|e| e == "flac") {
            all.push(path);
        }
    }
    all.sort();
    all
}

fn made_up(i: usize, id: String) -> Track {
    Track {
        id: TrackId::new(id),
        title: format!("Música número {i} com um título que não cabe na linha"),
        artist: format!("Artista {}", i / 40),
        album_artist: format!("Artista {}", i / 40),
        album: format!("Álbum {} de um nome bastante comprido", i / 10),
        number: (i % 10) as u32 + 1,
        seconds: 200.0 + i as f64 % 90.0,
        rate: 96_000,
        bits: Some(24),
        codec: "FLAC".into(),
        ..Default::default()
    }
}

fn filter(kind: Kind, hz: f32, gain: f32, q: f32) -> Filter {
    Filter {
        kind,
        hz,
        gain,
        q,
        ..Default::default()
    }
}

/// The app as it opens with this library, paused in the middle of its queue.
fn open(name: &str, size: [f32; 2], tracks: usize, settings: Settings) -> Phone {
    let one = ANDROID.lock().unwrap_or_else(|e| e.into_inner());
    bridge::ALLOWED.store(false, SeqCst);
    bridge::ROUTED.store(2, SeqCst);
    *bridge::INSETS.lock().unwrap() = [0, 56, 0, 48];
    bridge::plug(OUTPUTS);
    usb::plug(Vec::new(), false);
    let dir = std::env::temp_dir().join(format!("sixhz-screens-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let own = own_tracks(tracks);
    let of_pc: Vec<Track> = (0..if settings.pc.is_some() { 60 } else { 0 })
        .map(|i| made_up(i, format!("pc:{}", token(i))))
        .collect();
    let ids = own.iter().chain(&of_pc).map(|t| t.id.clone());
    let queue = SavedQueue {
        tracks: ids.enumerate().map(|(i, id)| (id, i as u64)).collect(),
        current: Some(3),
        position: 73.0,
        ..Default::default()
    };
    store::save(&dir, "library.json", &own).unwrap();
    store::save(&dir, "pc-library.json", &of_pc).unwrap();
    store::save(&dir, "settings.json", &settings).unwrap();
    store::save_queue(&dir, &queue, &SavedQueue::default()).unwrap();
    let h = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(move |cc| App::new(cc, dir));
    bridge::ALLOWED.store(true, SeqCst);
    let mut phone = Phone {
        h,
        size,
        name: name.into(),
        _one: one,
    };
    phone.settle();
    phone
}

impl Phone {
    fn settle(&mut self) {
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(10));
            self.h.step();
        }
    }

    fn app(&mut self) -> &mut App {
        self.h.state_mut()
    }

    fn tap(&mut self, label: &str) {
        // The last one is in front, when a page below a sheet has one too.
        let node = self.h.get_all_by_label(label).last().unwrap();
        let end = self.size[1] - 24.0;
        if node.rect().bottom() > end || node.rect().top() < 30.0 {
            node.scroll_to_me();
            self.settle();
        }
        self.h.get_all_by_label(label).last().unwrap().click();
        self.settle();
    }

    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(self.h.state()) {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(20));
            self.h.step();
        }
    }

    /// One tap there.
    fn press(&mut self, at: Pos2) {
        self.h.drag_at(at);
        self.h.step();
        self.h.drop_at(at);
        self.settle();
    }

    /// The finger goes from one place to another, slowly enough to be a drag.
    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.h.drag_at(from);
        self.h.step();
        for i in 1..=6 {
            let at = from + (to - from) * (i as f32 / 6.0);
            self.h.event(Event::PointerMoved(at));
            self.h.step();
        }
        self.h.drop_at(to);
        self.settle();
    }

    /// Saves the screen, and checks that no control of it leaves the sides or is too small.
    fn look(&mut self, screen: &str) {
        self.settle();
        let width = self.size[0];
        for node in self.h.root().children_recursive() {
            let Some(label) = node.accesskit_node().label() else {
                continue;
            };
            let r = node.rect();
            assert!(
                r.left() >= -0.5 && r.right() <= width + 0.5,
                "{screen}: “{label}” leaves the screen: {r:?}"
            );
            let role = format!("{:?}", node.accesskit_node().role());
            if role == "Button" || role == "Tab" {
                assert!(
                    r.width() >= 47.0 && r.height() >= 47.0,
                    "{screen}: “{label}” is too small for a finger: {r:?}"
                );
            }
        }
        if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
            let file = format!("{}-{screen}.png", self.name);
            let image = self.h.render().unwrap();
            image.save(PathBuf::from(dir).join(file)).unwrap();
        }
    }

    /// Also that all of a sheet is above the bar of the system, but on the shortest screen, where
    /// it scrolls.
    fn look_whole(&mut self, screen: &str, last: &str) {
        self.look(screen);
        if self.size[1] < 600.0 {
            return;
        }
        let r = self.h.get_all_by_label(last).last().unwrap().rect();
        let end = self.size[1] - 24.0;
        assert!(r.bottom() <= end + 0.5, "{screen}: “{last}” is cut: {r:?}");
    }

    fn show(&mut self, sheets: &[Sheet]) {
        self.app().sheets = sheets.to_vec();
        self.settle();
    }
}

fn tuned() -> Settings {
    Settings {
        equalizer: Equalizer {
            on: true,
            mode: Mode::Parametric,
            parametric: Parametric {
                name: "Sennheiser HD 600".into(),
                preamp: -3.0,
                filters: vec![
                    filter(Kind::LowShelf, 105.0, 5.5, 0.7),
                    filter(Kind::Peak, 180.0, -3.1, 0.53),
                    filter(Kind::Peak, 1446.0, 2.4, 1.85),
                    filter(Kind::HighShelf, 10_000.0, -2.0, 0.7),
                ],
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A phone of 360 by 640 points, a tall one, and the narrowest that large letters make.
const SIZES: [(&str, [f32; 2]); 3] = [
    ("small", [360.0, 640.0]),
    ("tall", [412.0, 892.0]),
    ("narrow", [300.0, 560.0]),
];

#[test]
fn the_screens_fit_every_phone() {
    for (name, size) in SIZES {
        let mut p = open(name, size, 400, tuned());
        p.look("01-albums");
        p.tap("Artistas");
        p.look("02-artists");
        p.tap("Faixas");
        p.look("03-tracks");
        p.app().tab = Tab::Search;
        p.app().search = "musica".into();
        p.look("04-search");
        p.app().tab = Tab::Settings;
        p.look("05-settings");
        p.app().tab = Tab::Home;
        p.show(&[Sheet::Player]);
        p.look_whole("06-player", "Fila");
        p.show(&[Sheet::Path]);
        p.look("07-path");
        p.show(&[Sheet::Queue]);
        p.look("08-queue");
        p.show(&[Sheet::Sound]);
        p.look("09-sound-parametric");
        p.tap("Gráfico");
        p.look("10-sound-graphic");
        p.show(&[Sheet::Number(Number::Gain(0))]);
        p.look_whole("11-number", "Pronto");
        p.show(&[Sheet::Name]);
        p.look_whole("12-name", "Salvar");
        let dac = DeviceInfo {
            id: "usb:2972:0047".into(),
            name: "FiiO K3".into(),
        };
        usb::plug(vec![dac], false);
        p.show(&[Sheet::Output]);
        p.look("13-output");
        p.show(&[Sheet::Sleep]);
        p.look("14-sleep");
    }
}

#[test]
fn the_screens_fit_in_a_light_theme_and_larger_letters() {
    let settings = Settings {
        theme: "paper".into(),
        ..tuned()
    };
    let mut p = open("paper", [360.0, 740.0], 60, settings);
    p.show(&[Sheet::Sound]);
    p.look("sound");
    p.show(&[Sheet::Player]);
    p.look_whole("player", "Fila");
    p.show(&[]);
    *bridge::FONT.lock().unwrap() = 1.3;
    std::thread::sleep(Duration::from_millis(1100));
    p.settle();
    let zoom = p.h.ctx.zoom_factor();
    *bridge::FONT.lock().unwrap() = 1.0;
    assert!((zoom - 1.2).abs() < 0.01, "as far as 300 points: {zoom}");
}

#[test]
fn a_library_of_thousands_opens_and_draws_at_once() {
    let mut p = open("thousands", [360.0, 740.0], 8000, Settings::default());
    assert!(p.app().player.entries().len() >= 8000);
    p.tap("Faixas");
    for sheets in [vec![], vec![Sheet::Queue]] {
        p.show(&sheets);
        let start = Instant::now();
        for _ in 0..10 {
            p.h.step();
        }
        let each = start.elapsed() / 10;
        // A test is built without optimisation: the app takes a small part of this.
        assert!(each < Duration::from_millis(150), "{sheets:?}: {each:?}");
    }
    // The queue opens where the music is, not at its top.
    let title = p.app().player.current().unwrap().track.title.clone();
    assert!(p.app().player.entries()[3].track.title == title);
}

#[test]
fn filters_move_with_the_finger_and_a_profile_comes_in() {
    let mut p = open("drag", [360.0, 740.0], 60, tuned());
    p.show(&[Sheet::Sound]);
    let before = p.app().settings.equalizer.parametric.filters[2];
    // The third point: 1446 Hz, +2.4 dB. Its place comes from what the page draws.
    let panel = p.curve();
    let plot = sixhz_screens::tuning::Plot(panel);
    let from = plot.at(before.hz, before.gain);
    p.drag(
        from + vec2(5.0, 4.0),
        plot.at(4000.0, -6.0) + vec2(5.0, 4.0),
    );
    let after = p.app().settings.equalizer.parametric.filters[2];
    assert!((after.hz / 4000.0 - 1.0).abs() < 0.05, "{after:?}");
    assert!((after.gain + 6.0).abs() < 0.5, "{after:?}");
    p.look("moved");
    p.tap("Desligar filtro");
    assert!(!p.app().settings.equalizer.parametric.filters[2].on);
    p.tap("Aumentar: Ganho");
    let gain = p.app().settings.equalizer.parametric.filters[2].gain;
    assert!((gain - after.gain - 0.5).abs() < 0.01);

    *bridge::PROFILE.lock().unwrap() = Some(Profile {
        name: "Meu fone ParametricEQ.txt".into(),
        text: Some("Preamp: -4.0 dB\nFilter 1: ON PK Fc 100 Hz Gain 4.0 dB Q 1.0\n".into()),
    });
    p.settle();
    let e = p.app().settings.equalizer.clone();
    assert_eq!(e.parametric.name, "Meu fone");
    assert_eq!(e.parametric.filters.len(), 1);

    // Typed on the keypad.
    p.show(&[Sheet::Sound, Sheet::Number(Number::Preamp)]);
    for key in ["2", ",", "5", "±"] {
        p.key(key);
    }
    p.tap("Pronto");
    assert_eq!(p.app().settings.equalizer.parametric.preamp, -2.5);
    assert_eq!(p.app().sheets, [Sheet::Sound]);
}

impl Phone {
    /// The inside of the curve, below the title of the sheet, as `som.rs` places it.
    fn curve(&mut self) -> Rect {
        let title = self.h.get_by_label("Equalizador ligado").rect();
        let below = self.h.get_by_label("Gráfico").rect();
        let left = 16.0;
        let panel = Rect::from_min_max(
            pos2(left, title.bottom() + 8.0),
            pos2(self.size[0] - left, below.top() - 8.0),
        );
        Rect::from_min_max(panel.min + vec2(34.0, 14.0), panel.max - vec2(16.0, 24.0))
    }

    /// Types a key of the keypad.
    fn key(&mut self, key: &str) {
        self.h.get_by_label(key).click();
        self.settle();
    }
}

#[test]
fn the_output_is_chosen_and_followed() {
    let mut p = open("outputs", [360.0, 740.0], 60, Settings::default());
    p.show(&[Sheet::Output]);
    assert_eq!(p.app().output_name(), "Alto-falante");
    p.tap("Fone Bluetooth de Nome Muito Comprido XM5");
    assert_eq!(p.app().settings.output.kind, "bluetooth");
    // Android sends it elsewhere, and the list says so.
    p.look("elsewhere");
    bridge::ROUTED.store(29, SeqCst);
    p.look("there");
    // It goes away and comes back under another number.
    bridge::ROUTED.store(2, SeqCst);
    bridge::plug("2\t2\t48000\tSM-S911B\n");
    p.look("gone");
    assert_eq!(p.app().settings.output.kind, "bluetooth");
    bridge::plug(&OUTPUTS.replace("29\t", "77\t"));
    p.settle();
    bridge::ROUTED.store(77, SeqCst);
    p.settle();
    assert_eq!(
        p.app().output_name(),
        "Fone Bluetooth de Nome Muito Comprido XM5"
    );

    // A DAC asks first, and is chosen once the listener says yes.
    let dac = DeviceInfo {
        id: "usb:2972:0047".into(),
        name: "FiiO K3".into(),
    };
    usb::plug(vec![dac], false);
    p.settle();
    p.tap("FiiO K3 (direto, sem o Android)");
    assert_eq!(p.app().settings.output.direct(), Some("usb:2972:0047"));
    p.look("direct-not-allowed");
    // The answer was no. Tapped again, Android asks again.
    let asked = usb::ASKED.load(SeqCst);
    p.tap("FiiO K3 (direto, sem o Android)");
    assert_eq!(usb::ASKED.load(SeqCst), asked + 1);
    let dac = usb::list();
    usb::plug(dac, true);
    bridge::ROUTED.store(0, SeqCst);
    p.settle();
    assert_eq!(p.app().output_name(), "FiiO K3");
    p.look("direct-rates-unknown");
    *usb::RATES.lock().unwrap() = vec![44_100, 48_000, 96_000, 192_000, 384_000];
    p.settle();
    p.tap("384 kHz");
    assert_eq!(p.app().settings.rate, Rate::Fixed(384_000));
    p.look("direct");
    usb::RATES.lock().unwrap().clear();

    // Its volume is in the player, and moves from where it is.
    p.show(&[Sheet::Player]);
    p.look_whole("dac-player", "Fila");
    let slider = p.h.get_by_label("Volume do DAC").rect();
    let at = |part: f32| {
        pos2(
            slider.left() + 10.0 + part * (slider.width() - 20.0),
            slider.center().y,
        )
    };
    p.press(at(0.95));
    assert_eq!(usb::volume(), 0.2, "one tap made it louder");
    p.drag(at(0.3), at(0.5));
    assert!((usb::volume() - 0.4).abs() < 0.015, "{}", usb::volume());
    p.drag(at(0.1), at(0.95));
    assert_eq!(usb::volume(), 0.6, "one drag went to the top");
    p.look("dac-player-held-back");
    p.drag(at(0.6), at(0.9));
    assert!((usb::volume() - 0.9).abs() < 0.015, "{}", usb::volume());
    p.press(at(0.2));
    assert!((usb::volume() - 0.2).abs() < 0.015);

    p.show(&[Sheet::Output]);
    p.tap("Automático");
    p.tap("Igual ao Android (48 kHz)");
    assert_eq!(p.app().settings.rate, Rate::Android);
}

/// A PC that plays, or an old one without the queue, as far as the phone asks.
struct FakePc {
    address: String,
    asked: Arc<Mutex<Vec<String>>>,
    queue: Arc<Mutex<link::Queue>>,
}

fn fake_pc(new: bool) -> FakePc {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let pc = FakePc {
        address: listener.local_addr().unwrap().to_string(),
        asked: Arc::default(),
        queue: Arc::new(Mutex::new(link::Queue {
            tracks: (0..60)
                .map(|i| link::Queued {
                    id: token(i),
                    uid: i as u64 + 100,
                    ord: i as u64,
                    title: format!("Música {i} no PC"),
                    artist: "Artista do PC".into(),
                })
                .collect(),
            current: Some(20),
            position: 61.0,
            playing: true,
            ..Default::default()
        })),
    };
    let (asked, queue) = (pc.asked.clone(), pc.queue.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (asked, queue) = (asked.clone(), queue.clone());
            std::thread::spawn(move || answer(stream, new, &asked, &queue));
        }
    });
    pc
}

fn answer(
    mut stream: std::net::TcpStream,
    new: bool,
    asked: &Mutex<Vec<String>>,
    queue: &Mutex<link::Queue>,
) {
    let mut got = Vec::new();
    let mut part = [0; 4096];
    let (head, length) = loop {
        let n = stream.read(&mut part).unwrap_or(0);
        got.extend_from_slice(&part[..n]);
        let text = String::from_utf8_lossy(&got).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let length = (text.split("Content-Length: ").nth(1))
                .and_then(|l| l.split("\r\n").next()?.parse::<usize>().ok())
                .unwrap_or(0);
            break (text[..end].to_string(), end + 4 + length);
        }
        if n == 0 {
            return;
        }
    };
    while got.len() < length {
        let n = stream.read(&mut part).unwrap_or(0);
        if n == 0 {
            return;
        }
        got.extend_from_slice(&part[..n]);
    }
    let line = head.lines().next().unwrap_or_default().to_string();
    let path = line.split(' ').nth(1).unwrap_or_default().to_string();
    let method = line.split(' ').next().unwrap_or_default().to_string();
    let (status, body) = match (method.as_str(), path.split('?').next().unwrap_or_default()) {
        ("GET", link::STATE) => {
            if path.contains("v=1") {
                // No news for a while.
                std::thread::sleep(Duration::from_millis(400));
            }
            let q = queue.lock().unwrap().clone();
            let at = q.current.unwrap_or(0);
            let mut state = serde_json::json!({
                "v": 1, "playing": q.playing, "position": q.position, "volume": 0.6,
                "shuffle": false, "repeat": "all",
                "track": { "uid": at + 100, "title": "Uma música que toca no PC com nome comprido",
                    "artist": "Artista do PC", "album": "Álbum do PC", "duration": 240.0,
                    "cover": "/cover/00000000000000aa?r=0", "favorite": true },
            });
            if new {
                state["queue"] = 1.into();
            }
            (200, state.to_string())
        }
        ("GET", link::QUEUE) if new => {
            (200, serde_json::to_string(&*queue.lock().unwrap()).unwrap())
        }
        ("POST", link::QUEUE) if new => {
            *queue.lock().unwrap() =
                serde_json::from_slice(&got[length - body_length(&head)..]).unwrap();
            (200, "{}".into())
        }
        ("POST", "/api/pause" | "/api/queue") if !new => (404, String::new()),
        ("POST", _) => (200, "{}".into()),
        _ => (404, String::new()),
    };
    asked.lock().unwrap().push(format!("{method} {path}"));
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn body_length(head: &str) -> usize {
    (head.split("Content-Length: ").nth(1))
        .and_then(|l| l.lines().next()?.parse().ok())
        .unwrap_or(0)
}

fn paired(pc: &FakePc) -> Settings {
    Settings {
        pc: Some(Pc {
            address: pc.address.clone(),
            key: "00112233445566778899aabbccddeeff".into(),
            name: "ESCRITORIO".into(),
        }),
        ..Default::default()
    }
}

#[test]
fn the_music_passes_to_the_pc_is_controlled_and_comes_back() {
    for (name, size) in SIZES {
        let pc = fake_pc(true);
        let mut p = open(&format!("pc-{name}"), size, 20, paired(&pc));
        // It is asked once the page shows it, and not before.
        pc.asked.lock().unwrap().clear();
        p.settle();
        assert!(pc.asked.lock().unwrap().is_empty());
        p.app().tab = Tab::Pc;
        p.settle();
        p.until("the PC", |_| !pc.asked.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(200));
        p.look("1-page");
        p.tap("Controlar o PC");
        p.look_whole("2-player", "Tocar no PC a fila daqui");
        p.tap("Fila do PC");
        p.until("the queue", |_| {
            let asked = pc.asked.lock().unwrap();
            asked.iter().any(|a| a == "GET /api/queue")
        });
        std::thread::sleep(Duration::from_millis(100));
        p.look("3-queue");
        p.tap("Fechar");
        for button in ["Próxima", "Favorita no PC", "Aleatório", "Pausar"] {
            p.tap(button);
        }
        p.until("the orders", |_| {
            let asked = pc.asked.lock().unwrap();
            ["next", "favorite", "shuffle?on=1", "toggle"]
                .iter()
                .all(|o| asked.contains(&format!("POST /api/{o}")))
        });

        // The PC takes the queue: 60 of its tracks, and not those that only the phone has.
        let before = p.app().player.entries().len();
        p.tap("Tocar no PC a fila daqui");
        p.until("the pass", |a| a.remote.on);
        assert_eq!(pc.queue.lock().unwrap().tracks.len(), 60);
        p.show(&[]);
        p.look("4-on-pc");
        p.show(&[Sheet::Output]);
        p.look("5-output");

        // And gives it back with the place it reached, paused here as it was there.
        {
            let mut q = pc.queue.lock().unwrap();
            (q.current, q.position, q.playing) = (Some(7), 33.0, false);
        }
        p.tap("Automático");
        p.until("the way back", |a| !a.remote.on);
        let app = p.app();
        assert!(!app.player.is_playing());
        assert_eq!(app.player.position(), 33.0);
        assert_eq!(
            app.player.entries().len(),
            before,
            "its own tracks were lost"
        );
        let id = app.player.current().unwrap().track.id.clone();
        assert_eq!(id.as_str(), format!("pc:{}", token(7)));
    }
}

#[test]
fn an_older_pc_is_controlled_and_asked_to_be_updated() {
    let pc = fake_pc(false);
    let mut p = open("old-pc", [360.0, 740.0], 20, paired(&pc));
    p.app().tab = Tab::Pc;
    p.settle();
    p.show(&[Sheet::Pc]);
    std::thread::sleep(Duration::from_millis(200));
    p.look("player");
    p.tap("Fila do PC");
    p.look("queue");
    p.show(&[Sheet::Pc]);
    p.tap("Tocar no PC a fila daqui");
    p.until("the refusal", |a| !a.remote.moving());
    assert!(!p.app().remote.on);
    p.look("refused");
}
