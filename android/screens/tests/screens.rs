//! Draws the screens of the phone and presses their buttons. Nothing here makes a sound: the player
//! is never told to play.

use eframe::egui::{Event, Pos2, Rect, pos2, vec2};
use egui_kittest::{Harness, kittest::NodeT, kittest::Queryable};
use sixhz_screens::app::{App, Page, Sheet, Shelf, Tab};
use sixhz_screens::bridge::{self, Profile};
use sixhz_screens::client::Pc;
use sixhz_screens::edit;
use sixhz_screens::eq::{Equalizer, Filter, Kind, Mode, Parametric};
use sixhz_screens::library::Track;
use sixhz_screens::link;
use sixhz_screens::listens::Listen;
use sixhz_screens::lists::Listed;
use sixhz_screens::loudness::Leveling;
use sixhz_screens::output::{Aim, DeviceInfo};
use sixhz_screens::outs::{Chosen, Rate};
use sixhz_screens::queue::SavedQueue;
use sixhz_screens::smart::Rule;
use sixhz_screens::source::TrackId;
use sixhz_screens::store::{self, Settings};
use sixhz_screens::sync;
use sixhz_screens::tags;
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

/// What was heard before the app with this name opens.
static HEARD: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The app as it opens with this library, paused in the middle of its queue.
fn open(name: &str, size: [f32; 2], tracks: usize, settings: Settings) -> Phone {
    let one = ANDROID.lock().unwrap_or_else(|e| e.into_inner());
    bridge::ALLOWED.store(false, SeqCst);
    bridge::ROUTED.store(2, SeqCst);
    *bridge::INSETS.lock().unwrap() = [0, 56, 0, 48];
    bridge::plug(OUTPUTS);
    usb::plug(Vec::new(), false);
    usb::set_volume(0.2);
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
    for (of, heard) in HEARD.lock().unwrap().iter() {
        if of == name {
            std::fs::write(dir.join("listens.jsonl"), heard).unwrap();
        }
    }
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
        // Above the tabs, which are there when nothing is in front of them.
        let end = self.size[1] - 100.0;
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

    /// Waits for these words to be on the screen.
    fn shown(&mut self, words: &str) {
        let start = Instant::now();
        while self.h.query_all_by_label_contains(words).next().is_none() {
            assert!(start.elapsed() < Duration::from_secs(10), "{words}");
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
fn the_last_steps_of_the_sound_are_chosen_and_the_basic_mode_leaves_them_out() {
    use sixhz_screens::{resample::Cut, shape::Dither};
    let mut p = open("steps", [380.0, 2600.0], 12, tuned());
    p.show(&[Sheet::Output]);
    p.tap("Fase mínima");
    p.tap("Noise shaping");
    p.look_whole("output-steps", "Noise shaping");
    usb::plug(
        vec![DeviceInfo {
            id: "usb:2972:0047".into(),
            name: "FiiO K3".into(),
        }],
        false,
    );
    p.settle();
    p.tap("Até 384 kHz");
    assert_eq!(p.app().settings.rate, Rate::Up(384_000));
    assert_eq!(
        p.app().player.out_rate(),
        Aim::Own,
        "the mixer would undo it"
    );
    p.show(&[Sheet::Sound]);
    p.tap("Sensação");
    let bass = p.h.get_by_label("grave: de menos grave a mais grave");
    let end = bass.rect().right_center() - vec2(14.0, 0.0);
    p.drag(end - vec2(60.0, 0.0), end);
    let e = p.app().settings.equalizer.clone();
    assert!(e.on && e.feel[0] > 0.9, "{:?}", e.feel);
    p.look_whole("sound-feel", "Um para cada saída");
    p.tap("Reforçar baixinho");
    p.tap("80%");
    p.tap("Um para cada saída");
    p.look_whole("sound-steps", "Um para cada saída");
    p.tap("Super slowed");
    p.look_whole("sound-effect", "Super slowed");
    let effect = p.app().settings.effect;
    assert_eq!((effect.speed, effect.reverb), (75, 60));
    assert_eq!(p.app().player.effect(), effect);
    let chosen = p.app().settings.shaping.clone();
    assert_eq!((chosen.cut, chosen.dither), (Cut::Minimum, Dither::Shaped));
    assert!(chosen.loudness.on && chosen.loudness.from == 80);
    assert_eq!(p.app().player.shaping(), chosen);
    assert!(p.app().settings.own_equalizers);
    let ctx = p.h.ctx.clone();
    p.app().set_basic(&ctx, true);
    assert_eq!(p.app().player.shaping(), Default::default());
    assert_eq!(p.app().settings.shaping, chosen);
    assert!(!p.app().player.effect().is_on());
    p.app().set_basic(&ctx, false);
    assert_eq!(p.app().player.shaping(), chosen);
    assert_eq!(p.app().player.effect(), effect);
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

/// A WAV file of 16 bits with these samples.
fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut all = b"RIFF".to_vec();
    all.extend((size + 36).to_le_bytes());
    all.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    all.extend(rate.to_le_bytes());
    all.extend((rate * 2).to_le_bytes());
    all.extend(b"\x02\0\x10\0data");
    all.extend(size.to_le_bytes());
    all.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    all
}

#[test]
fn a_room_correction_is_chosen_switched_and_removed() {
    let mut p = open("room", [360.0, 740.0], 60, Settings::default());
    p.show(&[Sheet::Sound]);
    *bridge::FILE.lock().unwrap() = Some(("Sala.wav".into(), wav(&[16_000, 4000, -900], 48_000)));
    p.settle();
    assert!(p.app().settings.room.on && p.app().impulse().is_some());
    assert_eq!(p.app().player.extras().len(), 1);
    for name in ["Volume igual", "Desligada"] {
        p.h.get_by_label(name).scroll_to_me();
        p.settle();
    }
    p.look("1-chosen");
    p.tap("Desligada");
    assert!(!p.app().settings.room.on && p.app().player.extras().is_empty());
    p.tap("Ligada");
    p.tap("Remover");
    assert!(p.app().settings.room.name.is_empty());
    *bridge::FILE.lock().unwrap() = Some(("foto.jpg".into(), vec![1, 2, 3]));
    p.settle();
    assert!(p.app().settings.room.name.is_empty());

    p.show(&[Sheet::Output]);
    p.tap("DSD nativo");
    p.tap("Volume original");
    assert_eq!(p.app().settings.dsd, sixhz_screens::dsd::Way::Native);
    assert!(p.app().settings.dsd_quiet);
    p.look("2-dsd");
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

#[test]
fn the_music_goes_to_a_device_of_the_network() {
    let _alone = world();
    const DEVICE: &str = "<friendlyName>Receiver da sala</friendlyName><modelName>AV-100</modelName>\
        <UDN>uuid:1</UDN><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1\
        </serviceType><controlURL>/av</controlURL></service><service><serviceType>\
        urn:schemas-upnp-org:service:RenderingControl:1</serviceType><controlURL>/rc</controlURL>\
        <SCPDURL>/rc.xml</SCPDURL></service>";
    // The device always plays, and is at 30% of its volume.
    fn answer(_: &str, address: &str) -> Option<(u16, Vec<u8>)> {
        assert!(address.starts_with("http://127.0.0.1:9/"), "{address}");
        let said = "<CurrentTransportState>PLAYING</CurrentTransportState><RelTime>0:01:15\
                    </RelTime><CurrentVolume>30</CurrentVolume>";
        Some((200, said.into()))
    }
    let place = "http://127.0.0.1:9/d.xml";
    let from = "127.0.0.1:9".parse().unwrap();
    let device = sixhz_screens::dlna::describe(DEVICE, place, from).unwrap();
    for (name, size) in [("small", [320.0, 568.0]), ("usual", [360.0, 800.0])] {
        *bridge::WEB.lock().unwrap() = Some(answer);
        let settings = Settings {
            basic: false,
            ..Default::default()
        };
        let mut p = open(&format!("cast-{name}"), size, 60, settings);
        p.app().speakers.plant(vec![device.clone()]);
        p.show(&[Sheet::Output]);
        p.look("1-devices");
        p.tap("Receiver da sala");
        assert_eq!(p.app().output_name(), "Receiver da sala");
        p.look("2-chosen");
        p.show(&[Sheet::Player]);
        // As loud as the device was, and never louder than it was dragged to.
        p.until("its volume", |a| (a.player.volume() - 0.3).abs() < 0.01);
        p.look_whole("3-player", "Fila");
        let slider = p.h.get_by_label("Volume do aparelho").rect();
        let x = |part: f32| slider.left() + 10.0 + part * (slider.width() - 20.0);
        let y = slider.center().y;
        p.drag(pos2(x(0.3), y), pos2(x(0.45), y));
        let volume = p.app().player.volume();
        assert!((volume - 0.45).abs() < 0.03, "{volume}");
        // The basic mode has only the phone, and waits in silence.
        let ctx = p.h.ctx.clone();
        p.app().set_basic(&ctx, true);
        p.settle();
        assert!(p.app().player.casting().is_none() && !p.app().player.is_playing());
        p.show(&[Sheet::Output]);
        assert!(p.h.query_by_label("Receiver da sala").is_none());
        *bridge::WEB.lock().unwrap() = None;
    }
}

#[test]
fn the_accounts_of_qobuz_and_tidal_open_and_play() {
    let _alone = world();
    fn answer(_: &str, address: &str) -> Option<(u16, Vec<u8>)> {
        let is = |part: &str| address.contains(part);
        let album = |i: usize| {
            format!(
                r#"{{"id":"a{i}","title":"Um álbum de nome bastante comprido {i}",
                "artist":{{"name":"Artista {i}"}},"maximum_bit_depth":24,
                "maximum_sampling_rate":96,"url":"https://www.qobuz.com/album/a{i}"}}"#
            )
        };
        let song = |i: usize| {
            format!(
                r#"{{"id":{i},"title":"Faixa {i} com um título também comprido","duration":200,
                "performer":{{"name":"Artista"}},"maximum_bit_depth":24,
                "maximum_sampling_rate":96,"track_number":{i},"album":{}}}"#,
                album(i)
            )
        };
        let all = |one: &dyn Fn(usize) -> String, n: usize| {
            let items: Vec<String> = (1..=n).map(one).collect();
            format!(r#"{{"total":{n},"items":[{}]}}"#, items.join(","))
        };
        let body = if is("/user/login?") {
            r#"{"user_auth_token":"t","user":{"display_name":"Ana",
                "credential":{"label":"Studio"}}}"#
                .into()
        } else if is("type=albums") {
            format!(r#"{{"albums":{}}}"#, all(&album, 12))
        } else if is("type=tracks") || is("/album/get?") {
            format!(r#"{{"tracks":{}}}"#, all(&song, 12))
        } else if is("type=artists") {
            r#"{"artists":{"total":0,"items":[]}}"#.into()
        } else if is("/catalog/search?") {
            assert!(is("query=comprido"), "{address}");
            format!(
                r#"{{"albums":{},"tracks":{}}}"#,
                all(&album, 1),
                all(&song, 2)
            )
        } else {
            return None;
        };
        Some((200, body.into_bytes()))
    }
    for (name, size) in [("small", [320.0, 568.0]), ("usual", [360.0, 800.0])] {
        *bridge::WEB.lock().unwrap() = Some(answer);
        let settings = Settings {
            basic: false,
            ..Default::default()
        };
        let mut p = open(&format!("streaming-{name}"), size, 12, settings);
        p.app().tab = Tab::Settings;
        p.settle();
        p.tap("Qobuz e Tidal");
        p.look("1-form");
        let form = &mut p.app().desks[0].form;
        (form.app, form.key) = ("1".into(), "k".into());
        (form.email, form.password) = ("a@example.com".into(), "p".into());
        p.tap("Entrar");
        p.until("the sign-in", |a| a.desks[0].favorites.is_some());
        p.look("2-albums");
        // On the shortest screen too, the end of the list is reached.
        p.tap("12 faixas");
        p.h.get_by_label("12 faixas").scroll_to_me();
        for _ in 0..20 {
            p.h.event(Event::PointerMoved(pos2(size[0] / 2.0, size[1] / 2.0)));
            p.h.event(Event::MouseWheel {
                unit: eframe::egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -90.0),
                phase: eframe::egui::TouchPhase::Move,
                source: eframe::egui::MouseWheelSource::Unknown,
                modifiers: Default::default(),
            });
            p.h.step();
        }
        p.look("3-songs-end");

        p.h.get_by_label("12 faixas").scroll_to_me();
        p.settle();
        p.look("3-songs");
        p.app().desks[0].query = "comprido".into();
        p.h.get_by_label("Procurar").scroll_to_me();
        p.settle();
        p.tap("Procurar");
        p.until("the search", |a| a.desks[0].found.is_some());
        p.h.get_by_label("1 álbum").scroll_to_me();
        p.settle();
        p.tap("1 álbum");
        let found = p.app().desks[0].found.as_ref().unwrap().albums[0].clone();
        p.app().desks[0].open_album(&found);
        p.until("the album", |a| a.desks[0].album.is_some());
        p.look("4-album");
        // The way back closes the album first.
        p.h.key_press(eframe::egui::Key::BrowserBack);
        p.settle();
        assert_eq!(p.app().pages.last(), Some(&Page::Streaming));
        p.tap("Tidal");
        p.look("5-tidal");
        p.tap("Qobuz");
        p.h.get_by_label("Sair").scroll_to_me();
        p.settle();
        p.tap("Sair");
        assert!(p.app().desks[0].who().is_none());
        *bridge::WEB.lock().unwrap() = None;
    }
}

/// A PC that plays, or an old one without the queue, as far as the phone asks.
struct FakePc {
    address: String,
    asked: Arc<Mutex<Vec<String>>>,
    queue: Arc<Mutex<link::Queue>>,
    /// Its favourites, playlists and stars.
    lists: Arc<Mutex<sync::State>>,
}

fn fake_pc(new: bool) -> FakePc {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let pc = FakePc {
        address: listener.local_addr().unwrap().to_string(),
        asked: Arc::default(),
        lists: Arc::default(),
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
    let (asked, queue, lists) = (pc.asked.clone(), pc.queue.clone(), pc.lists.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (asked, queue, lists) = (asked.clone(), queue.clone(), lists.clone());
            std::thread::spawn(move || answer(stream, new, &asked, &queue, &lists));
        }
    });
    pc
}

fn answer(
    mut stream: std::net::TcpStream,
    new: bool,
    asked: &Mutex<Vec<String>>,
    queue: &Mutex<link::Queue>,
    lists: &Mutex<sync::State>,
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
    if path.starts_with(link::FILE) {
        asked.lock().unwrap().push(format!("{method} {path}"));
        // Each is a second of its own silence. The last one is gone.
        if path.ends_with(&token(9)) {
            let _ = write!(stream, "HTTP/1.1 404 X\r\nContent-Length: 0\r\n\r\n");
            return;
        }
        let file = wav(&[0; 48_000], 48_000);
        let from = (head.split("Range: bytes=").nth(1))
            .and_then(|r| r.split('-').next()?.parse::<usize>().ok())
            .unwrap();
        let _ = write!(
            stream,
            "HTTP/1.1 206 X\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\n\r\n",
            file.len() - from,
            file.len() - 1,
            file.len()
        );
        let _ = stream.write_all(&file[from..]);
        return;
    }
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
        ("POST", link::SYNC) if new => {
            let ask: sync::Ask =
                serde_json::from_slice(&got[length - body_length(&head)..]).unwrap();
            let mut lists = lists.lock().unwrap();
            if let Some(change) = ask.change {
                *lists = sync::merge(&change.base, &change.mine, &lists);
            }
            let seal = lists.seal();
            let answer = sync::Answer {
                book: 5,
                seal,
                state: (seal != ask.seal).then(|| lists.clone()),
                ..Default::default()
            };
            (200, serde_json::to_string(&answer).unwrap())
        }
        ("POST", "/api/pause" | "/api/queue" | link::SYNC) if !new => (404, String::new()),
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

#[test]
fn music_of_the_pc_is_copied_to_the_phone_and_plays_without_it() {
    for (name, size) in [("copies-small", [320.0, 568.0]), ("copies", [360.0, 740.0])] {
        let own = std::env::temp_dir().join(format!("sixhz-own-{name}"));
        let _ = std::fs::remove_dir_all(&own);
        let pc = fake_pc(true);
        let settings = paired(&pc);
        *bridge::OWN.lock().unwrap() = Some(own.clone());
        let mut p = open(name, size, 0, settings);
        *bridge::OWN.lock().unwrap() = None;
        p.app().tab = Tab::Pc;
        let lib = p.app().pc_lib.clone();
        let album = &lib.albums[0];
        p.app().pages = vec![Page::Album(Shelf::Pc, 0)];
        p.settle();
        p.look("1-album");
        let tracks = album.tracks.clone();
        assert_eq!(p.app().only_on_pc(&tracks).len(), tracks.len());
        p.app().download(&tracks);
        p.until("the copies", |a| !a.downloads.working());
        p.until("the library", |a| !a.lib.tracks.is_empty() && !a.scanning());
        let gone = tracks.iter().filter(|t| t.id.as_str().ends_with(&token(9)));
        let here = tracks.len() - gone.count();
        assert_eq!(p.app().downloads.size().0, here);
        p.look("2-album-here");

        // The same track now comes from the phone, with no word to the PC.
        let before = pc.asked.lock().unwrap().len();
        let copy = p.app().downloads.token_of(&tracks[0].id).unwrap();
        assert!(tracks[0].id.as_str().ends_with(&copy));
        assert!(p.app().has_copy(&tracks[0]));
        assert!(
            pc.asked.lock().unwrap()[before..]
                .iter()
                .all(|a| !a.contains(link::FILE))
        );

        p.app().pages.clear();
        p.app().tab = Tab::Settings;
        p.settle();
        p.h.get_by_label("Apagar as baixadas").scroll_to_me();
        p.look("3-settings");
        p.tap("Apagar as baixadas");
        p.tap("Apagar todas");
        assert_eq!(p.app().downloads.size(), (0, 0));
        let left = walkdir(&own.join("Baixadas do PC"));
        assert!(left.is_empty(), "{left:?}");

        // Everything at once, after it is said how much it is. The fake PC tells no sizes.
        p.app().tab = Tab::Pc;
        p.settle();
        p.look("4-pc");
        bridge::FREE.store(500_000_000, SeqCst);
        p.tap("Baixar tudo para o celular · 1 MB");
        p.shown("Agora não");
        p.look("5-all");
        p.tap("Agora não");
        bridge::FREE.store(64_000_000_000, SeqCst);
        p.tap("Baixar tudo para o celular · 1 MB");
        p.shown("O celular tem 64,0 GB livres");
        let all = p.app().pc_lib.tracks.len();
        p.tap(&format!("Baixar {all} músicas"));
        p.until("all the copies", |a| !a.downloads.working());
        assert_eq!(p.app().downloads.size().0, all - 1);
        p.look("6-all-here");
    }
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
fn playlists_hearts_and_stars_are_made_here_and_the_same_on_the_pc() {
    for (name, size) in SIZES {
        let pc = fake_pc(true);
        let mut p = open(&format!("lists-{name}"), size, 60, paired(&pc));
        p.tap("Pastas");
        p.look("0-folders");
        p.tap("Playlists");
        p.look("1-empty");
        p.tap("Nova playlist");
        p.app().lists.name = " Viagem ".into();
        p.look_whole("2-name", "Salvar");
        p.tap("Salvar");
        assert_eq!(p.app().lists.playlists()[0].name, "Viagem");
        p.look("3-new");

        // An album goes in whole, in its order.
        let album = p.app().lib.albums.iter().find(|a| a.tracks.len() > 3);
        let album = album.unwrap().tracks.clone();
        p.app().add_to_list(&album);
        p.look("4-choose");
        p.tap("Viagem");
        let titles = |p: &mut Phone| -> Vec<String> {
            let songs = &p.app().lists.playlists()[0].songs;
            songs.iter().map(|s| s.title.clone()).collect()
        };
        let mut order: Vec<String> = album.iter().map(|t| t.title.clone()).collect();
        assert_eq!(titles(&mut p), order);
        p.look("5-list");

        // Dragged by its handle, the first song goes after the second.
        let grip = |p: &mut Phone, title: &str| {
            let label = format!("Mover “{title}”");
            p.h.get_by_label(&label).rect().center()
        };
        let (a, b) = (grip(&mut p, &order[0]), grip(&mut p, &order[1]));
        p.drag(a, b + vec2(0.0, 20.0));
        order.swap(0, 1);
        assert_eq!(titles(&mut p), order);

        // What plays gets a heart and stars.
        p.show(&[Sheet::Player]);
        p.tap("Favoritar");
        p.tap("Nota");
        p.look("6-stars");
        p.tap("4 estrelas");
        p.show(&[Sheet::Player]);
        p.look_whole("7-player", "Fila");
        let track = p.app().player.current().unwrap().track.clone();
        assert!(p.app().is_favorite(&track));
        assert_eq!(p.app().stars(&track), 4);

        p.until("the count of the plays", |a| a.lists.ready());
        p.app().sync_now();
        p.until("the PC", |_| !pc.lists.lock().unwrap().playlists.is_empty());
        p.until("the answer", |a| !a.lists.syncing());
        {
            let mut lists = pc.lists.lock().unwrap();
            assert_eq!(lists.favorites[0].title, track.title);
            assert_eq!(lists.ratings[0].stars, 4);
            // The PC changes things too, with a song of its own.
            lists.ratings[0].stars = 2;
            lists.playlists[0].songs.truncate(2);
            let song = sync::Song {
                id: token(5),
                ..sync::Song::of(&made_up(5, String::new()), String::new())
            };
            let songs = vec![song];
            let name = "Do PC".into();
            lists.playlists.insert(0, sync::List { name, songs });
        }
        p.app().sync_now();
        p.until("the changes", |a| a.lists.playlists().len() == 2);
        assert_eq!(p.app().stars(&track), 2);
        // The page that was open is still of its own playlist.
        p.show(&[]);
        p.look("8-after");
        let nodes = p.h.get_all_by_label_contains("Mover").count();
        assert_eq!(nodes, 2);
        let shown = p.app().lists.shown(Listed::List(0), false);
        assert!(shown.tracks[0].is_some(), "a song of the PC was not found");
        p.app().pages.clear();
        p.look("9-lists");
        p.app().tab = Tab::Settings;
        p.settle();
        let node = p.h.get_by_label("Sincronizar agora");
        node.scroll_to_me();
        p.look("10-settings");

        p.app().open(Sheet::DeleteList(1));
        p.look("11-delete");
        p.tap("Excluir");
        assert_eq!(p.app().lists.playlists().len(), 1);
        p.app().sync_now();
        p.until("the deletion", |_| {
            pc.lists.lock().unwrap().playlists.len() == 1
        });
    }
}

fn now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_secs()
}

#[test]
fn what_was_heard_makes_playlists_and_a_retrospective() {
    for (name, size) in SIZES {
        let tracks = own_tracks(60);
        let mut heard = String::new();
        for (i, track) in tracks.iter().enumerate().take(20) {
            for n in 0..=(20 - i as u64) {
                let listen = Listen {
                    heard: 180.0,
                    ..Listen::new(track, now() - n * 7_000)
                };
                heard += &serde_json::to_string(&listen).unwrap();
                heard.push('\n');
            }
        }
        let name = format!("heard-{name}");
        HEARD.lock().unwrap().push((name.clone(), heard));
        let mut p = open(&name, size, 60, Settings::default());
        p.until("the count of the plays", |a| a.lists.ready());
        p.tap("Playlists");
        p.look("1-lists");
        p.tap("Automáticas");
        p.look("2-rules");
        p.tap("Mais tocadas do mês");
        p.look("3-most");
        let most = p.app().lists.shown(Listed::Smart(Rule::MonthTop), false);
        assert_eq!(most.songs.len(), 20);
        assert_eq!(most.songs[0].title, tracks[0].title);
        let never = p.app().lists.shown(Listed::Smart(Rule::Never), false);
        assert_eq!(never.songs.len(), 40);
        p.app().pages.clear();
        p.settle();
        p.tap("Retrospectiva");
        p.until("the sum", |_| true);
        p.settle();
        p.look("4-recap");
        let before = bridge::SHARED.lock().unwrap().len();
        // The player is over it in the smallest one.
        p.h.get_by_label("Compartilhar em imagem").scroll_to_me();
        p.settle();
        p.tap("Compartilhar em imagem");
        let start = Instant::now();
        while bridge::SHARED.lock().unwrap().len() == before {
            assert!(start.elapsed() < Duration::from_secs(60), "no picture");
            std::thread::sleep(Duration::from_millis(50));
            p.h.step();
        }
        assert!(bridge::SHARED.lock().unwrap()[before].starts_with(b"\x89PNG"));
        for (i, part) in ["As mais ouvidas", "Seus artistas", "Quando você ouve"]
            .iter()
            .enumerate()
        {
            p.h.get_by_label(part).scroll_to_me();
            p.look(&format!("{}-recap", i + 5));
        }
    }
}

/// A short sound, with what its tags say.
fn music(path: &std::path::Path, title: &str, rate: u32) {
    let data = vec![0u8; rate as usize * 4];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 4).to_le_bytes());
    wav.extend([4, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, wav).unwrap();
    let change = tags::Change {
        title: Some(title.into()),
        artist: Some("Ana".into()),
        album: Some("Céu".into()),
        ..Default::default()
    };
    let copy = path.with_extension("copy.wav");
    tags::make(path, &change, &copy).unwrap();
    std::fs::rename(copy, path).unwrap();
}

#[test]
fn songs_are_converted_on_the_phone() {
    let _alone = world();
    for (name, size) in [
        ("convert-small", [320.0, 568.0]),
        ("convert", [360.0, 740.0]),
    ] {
        let music_dir = std::env::temp_dir().join(format!("sixhz-screens-music-{name}"));
        let _ = std::fs::remove_dir_all(&music_dir);
        music(&music_dir.join("a.wav"), "Sol", 44_100);
        music(&music_dir.join("c.wav"), "Lua", 96_000);
        let mut p = open(name, size, 0, Settings::default());
        *bridge::MUSIC.lock().unwrap() = vec![music_dir.clone()];
        p.app().start_scan();
        p.until("the music", |a| !a.scanning());
        let tracks = p.app().lib.tracks.clone();
        p.app().open_converter(tracks);
        p.settle();
        p.look("1-choices");
        p.tap("FLAC");
        p.look("2-flac");
        p.tap("Converter 2 músicas");
        p.until("the new files", |a| a.lib.files().len() == 4);
        assert!(p.app().sheets.is_empty());
        p.look("3-done");
        let new = music_dir.join("Convertidas");
        let files = p.app().lib.files();
        let made = files
            .iter()
            .filter(|t| t.id.path().unwrap().starts_with(&new));
        assert_eq!(made.filter(|t| t.codec == "FLAC").count(), 2);
        bridge::MUSIC.lock().unwrap().clear();
    }
}

#[test]
fn tags_are_corrected_and_repeated_songs_go_to_the_trash() {
    let _alone = world();
    for (name, size) in SIZES {
        let music_dir = std::env::temp_dir().join(format!("sixhz-screens-music-{name}"));
        let _ = std::fs::remove_dir_all(&music_dir);
        let (a, b) = (music_dir.join("a.wav"), music_dir.join("sub/b.wav"));
        music(&a, "Sol", 44_100);
        music(&b, "Sol", 96_000);
        music(&music_dir.join("c.wav"), "Lua", 44_100);
        let mut p = open(&format!("tags-{name}"), size, 0, Settings::default());
        *bridge::MUSIC.lock().unwrap() = vec![music_dir.clone()];
        p.app().start_scan();
        p.until("the music", |a| !a.scanning());
        p.settle();
        let lib = p.app().lib.clone();
        assert_eq!(lib.files().len(), 3);

        // The name of a song is corrected in its file.
        let moon = lib.files().into_iter().find(|t| t.title == "Lua").unwrap();
        p.app().edit_tags(vec![moon.clone()]);
        p.look("1-edit");
        edit::type_title(p.app(), "Lua cheia");
        p.settle();
        p.tap("Salvar no arquivo");
        let there = |a: &App, title: &str| a.lib.files().iter().any(|t| t.title == title);
        p.until("the correction", |a| there(a, "Lua cheia") && !a.scanning());
        let read = sixhz_screens::library::read(moon.id.path().unwrap()).unwrap();
        assert_eq!((read.title.as_str(), &*read.artist), ("Lua cheia", "Ana"));
        assert!(p.app().sheets.is_empty());

        // The worse of the two goes, and only when Android is told so.
        p.app().tab = Tab::Settings;
        p.settle();
        p.tap("Músicas repetidas");
        p.look("2-twins");
        bridge::GRANT.store(false, SeqCst);
        p.tap("Mover 1 arquivo para a lixeira");
        bridge::GRANT.store(true, SeqCst);
        assert!(a.exists() && b.exists());
        p.tap("Mover 1 arquivo para a lixeira");
        p.until("the trash", |a| !a.scanning() && a.lib.files().len() == 2);
        assert!(!a.exists() && b.exists());
        p.look("3-none");
        bridge::MUSIC.lock().unwrap().clear();
    }
}

#[test]
fn the_words_follow_the_music_and_the_internet_is_only_asked_when_allowed() {
    let _alone = world();
    let folder = std::env::temp_dir().join("sixhz-screens-words");
    let _ = std::fs::remove_dir_all(&folder);
    let mut lines = String::new();
    for i in 0..60 {
        let text = "Um verso de mentira para ver como fica na tela";
        lines += &format!("[{:02}:{:02}.00]{text} {i}\n", i * 5 / 60, i * 5 % 60);
    }
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("x.lrc"), lines).unwrap();
    for (name, size) in SIZES {
        let mut p = open(&format!("words-{name}"), size, 60, Settings::default());
        p.show(&[Sheet::Player]);
        p.tap("Letra");
        p.until("no words", |_| true);
        p.look("1-none");
        fn answer(_: &str, address: &str) -> Option<(u16, Vec<u8>)> {
            assert!(address.starts_with("https://lrclib.net/api/get?artist_name=Artista%200&"));
            let words = r#"{"plainLyrics":"Verso um\nVerso dois","syncedLyrics":null}"#;
            Some((200, words.into()))
        }
        *bridge::WEB.lock().unwrap() = Some(answer);
        p.tap("Buscar letras na internet");
        p.shown("Verso dois");
        p.look("2-online");
        assert!(p.h.query_by_label_contains("Verso dois").is_some());
        *bridge::WEB.lock().unwrap() = None;
        // A file beside the music comes first.
        let track = Track {
            id: TrackId::local(&folder.join("x.flac")),
            ..made_up(0, String::new())
        };
        let saved = SavedQueue {
            tracks: vec![(track.id.clone(), 0)],
            current: Some(0),
            position: 73.0,
            ..Default::default()
        };
        let track = Arc::new(track);
        let find = |_: &TrackId| Some(track.clone());
        assert!(p.app().player.take_over(&saved, find, false));
        p.shown("tela 14");
        p.look("3-synced");
        assert!(p.h.query_by_label_contains("tela 14").is_some());
    }
}

#[test]
fn the_internet_tells_about_the_album_that_is_open() {
    let _alone = world();
    fn answer(_: &str, address: &str) -> Option<(u16, Vec<u8>)> {
        let is = |part: &str| address.contains(part);
        let body = if is("/ws/2/release-group/?query=") {
            assert!(is("artist%3A%22Artista%200%22"), "{address}");
            let title = "Álbum 0 de um nome bastante comprido";
            format!(
                r#"{{"release-groups":[{{"id":"a1","title":"{title}",
                "artist-credit":[{{"name":"Artista 0"}}]}}]}}"#
            )
        } else if is("/ws/2/release-group/a1?") {
            r#"{"relations":[{"type":"wikidata","url":{"resource":"https://w/Q1"}}]}"#.into()
        } else if is("/ws/2/release?") {
            r#"{"releases":[{"id":"b1"}]}"#.into()
        } else if is("/ws/2/release/b1?") {
            r#"{"relations":[{"type":"producer","artist":{"name":"Um nome bem comprido mesmo"}},
                {"type":"producer","artist":{"name":"Outro nome que também é comprido"}}],
                "label-info":[{"label":{"name":"Selo Azul"}}]}"#
                .into()
        } else if is("wikidata.org") {
            r#"{"entities":{"Q1":{"sitelinks":{"ptwiki":{"title":"X"}}}}}"#.into()
        } else if is("wikipedia.org") {
            let text = "Um texto de mentira sobre o álbum. ".repeat(20);
            let link = "https://pt.wikipedia.org/wiki/X";
            format!(r#"{{"query":{{"pages":[{{"extract":"{text}","canonicalurl":"{link}"}}]}}}}"#)
        } else {
            let text = "Uma resenha de mentira, com palavras. ".repeat(20);
            format!(
                r#"{{"reviews":[{{"id":"c1","user":{{"display_name":"Rui"}},
                "last_revision":{{"text":"{text}","rating":4}}}}]}}"#
            )
        };
        Some((200, body.into_bytes()))
    }
    for (name, size) in [("small", [320.0, 568.0]), ("all", [380.0, 2200.0])] {
        *bridge::WEB.lock().unwrap() = Some(answer);
        let mut p = open(&format!("about-{name}"), size, 12, Settings::default());
        let app = p.app();
        app.tab = Tab::Home;
        app.pages.push(Page::Album(Shelf::Phone, 0));
        p.settle();
        p.tap("Biografias, créditos e resenhas");
        assert!(p.app().settings.online_about);
        p.shown("Um texto de mentira");
        p.look("1-album");
        p.tap("Ler mais");
        p.tap("Ler a resenha toda");
        p.look("2-open");
        *bridge::WEB.lock().unwrap() = None;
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

#[test]
fn the_basic_mode_hides_the_rest_and_keeps_every_setting() {
    let dac = DeviceInfo {
        id: "usb:2972:0047".into(),
        name: "FiiO K3".into(),
    };
    for (name, size) in SIZES {
        let settings = Settings {
            output: Chosen::dac(&dac.id),
            rate: Rate::Fixed(96_000),
            leveling: Leveling::Track,
            ..tuned()
        };
        let mut p = open(&format!("mode-{name}"), size, 60, settings.clone());
        usb::plug(vec![dac.clone()], true);
        p.settle();
        let all = (Some(dac.id.clone()), true);
        assert_eq!(p.app().player.output(), all);
        assert_eq!(p.app().player.out_rate(), Aim::Fixed(96_000));
        p.app().tab = Tab::Settings;
        p.settle();
        p.tap("Básico");
        p.look("1-settings");
        assert!(p.app().settings.basic);
        assert_eq!(p.app().player.output(), (None, false));
        assert_eq!(p.app().player.out_rate(), Aim::Own);
        assert!(!p.app().equalizer().changes_sound());
        let sound = "Equalizador, crossfeed";
        assert!(p.h.query_by_label_contains(sound).is_none());
        p.app().tab = Tab::Home;
        p.show(&[Sheet::Player]);
        p.look_whole("2-player", "Fila");
        assert!(p.h.query_by_label("Som").is_none());
        p.show(&[Sheet::Output]);
        p.look("3-output");
        assert!(p.h.query_by_label_contains("direto").is_none());
        p.app().tab = Tab::Settings;
        p.show(&[]);
        p.tap("Avançado");
        assert_eq!(p.app().player.output(), all);
        assert_eq!(p.app().player.out_rate(), Aim::Fixed(96_000));
        let now = &p.app().settings;
        assert!(now.equalizer == settings.equalizer && now.leveling == settings.leveling);
        assert!(now.output == settings.output && now.rate == settings.rate);
    }
}

#[test]
fn each_output_has_a_limit_and_a_dac_never_goes_above_it() {
    let dac = DeviceInfo {
        id: "usb:2972:0047".into(),
        name: "FiiO K3".into(),
    };
    let settings = Settings {
        output: Chosen::dac(&dac.id),
        ..Default::default()
    };
    let mut p = open("limit", [360.0, 740.0], 60, settings);
    usb::plug(vec![dac.clone()], true);
    usb::set_volume(0.55);
    p.show(&[Sheet::Output]);
    p.tap("Limite: FiiO K3 (direto)");
    p.look("1-choices");
    p.tap("Até 40%");
    assert_eq!(usb::volume(), 0.4, "turned down at once");
    usb::set_volume(1.0);
    assert_eq!(usb::volume(), 0.4);
    // Without the limit it does not jump back up.
    p.tap("Sem limite");
    assert_eq!(usb::volume(), 0.4);
    p.tap("Até 40%");
    p.app().close();
    p.settle();
    p.look("2-output");
    p.tap("Limite: Fone Bluetooth de Nome Muito Comprido XM5");
    p.tap("Até 70%");
    let limits = &p.app().settings.limits;
    let of = |key: &str| limits.get(key).copied();
    assert_eq!(of("direct:usb:2972:0047"), Some(40));
    let phones = "bluetooth:Fone Bluetooth de Nome Muito Comprido XM5";
    assert_eq!(of(phones), Some(70));
    assert_eq!(of("speaker"), None);
    usb::plug(Vec::new(), false);
    sixhz_screens::limits::set(&Default::default());
}

#[test]
fn the_codec_is_shown_only_for_bluetooth_and_asked_for_on_a_tap() {
    let mut p = open("codec", [360.0, 740.0], 60, Settings::default());
    let ask = "Ver o codec do Bluetooth";
    let set = |text| *bridge::CODEC.lock().unwrap() = text;
    set("ask");
    p.show(&[Sheet::Path]);
    assert!(
        p.h.query_by_label(ask).is_none(),
        "the speaker has no codec"
    );
    bridge::ROUTED.store(29, SeqCst);
    p.settle();
    p.look("1-ask");
    assert!(p.h.query_by_label(ask).is_some());
    set("link");
    p.settle();
    p.look("2-link");
    let before = bridge::LINKED.load(SeqCst);
    p.tap(ask);
    assert_eq!(bridge::LINKED.load(SeqCst), before + 1);
    set(
        "{mCodecConfig:{codecName:LDAC,mCodecType:4,mSampleRate:0x8(96000),\
         mBitsPerSample:0x2(24),mCodecSpecific1:1000}}",
    );
    p.settle();
    p.look("3-ldac");
    assert!(p.h.query_by_label(ask).is_none());
    // Nothing plays here, so the path has no stages yet: the words are tested in `codec.rs`.
    set("");
    bridge::ROUTED.store(2, SeqCst);
}

/// What is copied and the internet are the same for all the tests: only one at a time.
static WORLD: Mutex<()> = Mutex::new(());

fn world() -> std::sync::MutexGuard<'static, ()> {
    WORLD.lock().unwrap_or_else(|e| e.into_inner())
}

/// A Navidrome with one album of three tracks.
fn navidrome(_: &str, address: &str) -> Option<(u16, Vec<u8>)> {
    let first = !address.contains("ffset=500");
    let answer = match address {
        a if a.contains("u=errado") => {
            r#""status":"failed","error":{"code":40,"message":"no"}"#.to_string()
        }
        a if a.contains("/getAlbumList2.view") && first => {
            r#""status":"ok","albumList2":{"album":[{"id":"a","artist":"Lia"}]}"#.to_string()
        }
        a if a.contains("/search3.view") && first => {
            let song = |i: u32| {
                format!(
                    r#"{{"id":"{i}","title":"Onda {i}","album":"Do servidor","albumId":"a",
                    "artist":"Lia","track":{i},"duration":200,"size":9000000,"suffix":"flac",
                    "samplingRate":96000,"bitDepth":24,"bitRate":2800}}"#
                )
            };
            let songs = [1, 2, 3].map(song).join(",");
            format!(r#""status":"ok","searchResult3":{{"song":[{songs}]}}"#)
        }
        a if a.contains(".view") => r#""status":"ok""#.to_string(),
        _ => return None,
    };
    let all = format!(r#"{{"subsonic-response":{{{answer}}}}}"#);
    Some((200, all.into_bytes()))
}

#[test]
fn the_music_of_a_server_joins_that_of_the_phone() {
    let _alone = world();
    *bridge::WEB.lock().unwrap() = Some(navidrome);
    for (name, size) in [
        ("servers-small", [320.0, 568.0]),
        ("servers", [360.0, 740.0]),
    ] {
        let basic = Settings {
            basic: true,
            ..Default::default()
        };
        let mut p = open(name, size, 60, basic);
        p.app().tab = Tab::Settings;
        p.settle();
        // Not at the very bottom, where the small player would be over it.
        p.h.get_by_label("Tema").scroll_to_me();
        p.settle();
        p.tap("Meus servidores");
        p.look("0-empty");
        p.tap("Adicionar servidor");
        for user in ["errado", "lia"] {
            for (label, text) in [
                ("Endereço do servidor", "192.168.0.10:4533"),
                ("Usuário do servidor", user),
                ("Senha do servidor", "segredo"),
            ] {
                *bridge::COPIED.lock().unwrap() = Some(text.into());
                p.tap(&format!("Colar {label}"));
            }
            p.look(&format!("1-form-{user}"));
            p.tap("Conectar");
            p.until("the server answers", |a| {
                !matches!(a.servers.adding(), Some(Ok(())))
            });
            p.settle();
            p.look(&format!("2-after-{user}"));
        }
        assert_eq!(p.app().lib.tracks.len(), 63);
        assert_eq!(
            p.app().lib.files().len(),
            60,
            "the index of the phone is the same"
        );
        p.app().sheets.clear();
        p.app().tab = Tab::Search;
        p.app().search = "onda".into();
        p.settle();
        p.look("3-search");
        let id = p.app().servers.list()[0].0.id.clone();
        p.app().servers.remove(&id);
        p.until("the tracks are gone", |a| a.lib.tracks.len() == 60);
    }
    *bridge::WEB.lock().unwrap() = None;
}

#[test]
fn lastfm_the_shared_queue_and_the_card() {
    let _alone = world();
    for (name, size) in [("social-small", [320.0, 568.0]), ("social", [360.0, 740.0])] {
        let mut p = open(name, size, 60, Settings::default());
        p.app().tab = Tab::Settings;
        p.settle();
        p.h.get_by_label("Fila compartilhada").scroll_to_me();
        p.look("1-settings");
        p.tap("Last.fm");
        *bridge::COPIED.lock().unwrap() = Some(format!(" {}\n", "ab".repeat(16)));
        p.tap("Colar API key");
        p.tap("Colar Shared secret");
        p.look("2-lastfm");
        p.tap("Criar minha chave");
        let opened = bridge::OPENED.lock().unwrap().last().cloned();
        assert_eq!(opened.as_deref(), Some(sixhz_screens::lastfm::NEW_KEY));

        p.show(&[Sheet::Queue]);
        p.look("3-queue");
        p.tap("Fila compartilhada");
        p.tap("Ligar a fila compartilhada");
        p.look("4-party");
        p.tap("Desligar");

        p.show(&[Sheet::Player]);
        p.look("5-player");
        let before = bridge::SHARED.lock().unwrap().len();
        p.tap("Card para compartilhar");
        let start = Instant::now();
        while bridge::SHARED.lock().unwrap().len() == before {
            assert!(start.elapsed() < Duration::from_secs(60), "no card");
            std::thread::sleep(Duration::from_millis(50));
            p.h.step();
        }
        let cards = bridge::SHARED.lock().unwrap();
        assert!(cards[before].starts_with(b"\x89PNG"));
    }
}

#[test]
fn the_spectrogram_of_a_track() {
    for (name, size) in [
        ("spectrum-small", [320.0, 568.0]),
        ("spectrum", [360.0, 740.0]),
    ] {
        let mut p = open(name, size, 60, Settings::default());
        p.show(&[Sheet::Player, Sheet::Path]);
        p.tap("Espectrograma e origem");
        let start = Instant::now();
        while !p.app().spectrum.as_ref().is_some_and(|s| s.is_ready()) {
            assert!(start.elapsed() < Duration::from_secs(60), "no picture");
            std::thread::sleep(Duration::from_millis(50));
            p.h.step();
        }
        p.look("1-spectrum");
    }
}

#[test]
fn the_settings_are_in_parts_and_the_names_on_top_go_to_each() {
    for (name, size) in SIZES {
        for basic in [false, true] {
            let settings = Settings {
                basic,
                ..Default::default()
            };
            let mode = if basic { "basic" } else { "advanced" };
            let mut p = open(&format!("parts-{name}-{mode}"), size, 60, settings);
            p.app().tab = Tab::Settings;
            p.settle();
            p.look("0-top");
            for (i, part) in ["Som e saída", "Internet e conexões", "Sobre"]
                .iter()
                .enumerate()
            {
                p.h.get_by_role_and_label(eframe::egui::accesskit::Role::Button, part)
                    .scroll_to_me();
                p.settle();
                p.h.get_by_role_and_label(eframe::egui::accesskit::Role::Button, part)
                    .click();
                p.settle();
                p.settle();
                let title = p.h.get_all_by_label(part).last().unwrap().rect();
                // The last parts of the basic mode are short and stop at the bottom.
                if !basic && *part != "Sobre" {
                    assert!(title.top() < 140.0, "{part} is not on top: {title:?}");
                }
                p.look(&format!("{}-{part}", i + 1));
            }
            assert_eq!(p.h.query_by_label("Músicas repetidas").is_some(), !basic);
        }
    }
}
