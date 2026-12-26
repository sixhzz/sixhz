//! Drives the whole app without a window: clicks through it, plays real files (muted) and saves
//! screenshots. It needs a sound device and a folder of music, so it only runs on request:
//!
//! ```text
//! SIXHZ_DEMO=<music folder> SIXHZ_SHOTS=<output folder> cargo test -- --ignored --test-threads=1
//! ```

use crate::app::App;
use crate::crossfeed::Crossfeed;
use crate::decode::tests::temp;
use crate::loudness::Leveling;
use crate::store::{Settings, Store};
use crate::widgets::install_theme;
use eframe::egui::{Key, Modifiers, ViewportCommand, ViewportId, WindowLevel};
use egui_kittest::{Harness, kittest::Queryable};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn open(name: &str, exclusive: bool) -> Harness<'static, App> {
    let demo = PathBuf::from(std::env::var_os("SIXHZ_DEMO").expect("set SIXHZ_DEMO"));
    open_at(name, demo, exclusive)
}

fn open_at(name: &str, demo: PathBuf, exclusive: bool) -> Harness<'static, App> {
    let dir = temp(name);
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir);
    store
        .save_settings(&Settings {
            folders: vec![demo],
            volume: 0.0,
            exclusive,
            // Most tests count what is in the queue.
            autoplay: false,
            ..Default::default()
        })
        .unwrap();
    launch(store)
}

fn launch(store: Store) -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size([1240.0, 800.0])
        .wgpu()
        .build_eframe(|cc| App::new(cc, store));
    wait(&mut h, "the library", |a| {
        !a.scanning() && !a.lib.tracks.is_empty()
    });
    settle(&mut h);
    h
}

fn wait(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&App) -> bool) {
    wait_up_to(h, Duration::from_secs(15), what, done);
}

/// The measures of the library run at the lowest priority, so a busy PC can hold them up for long.
fn measured(h: &mut Harness<'static, App>) {
    let done = |a: &App| a.sounds.missing() == 0;
    wait_up_to(h, Duration::from_secs(90), "the measures", done);
}

fn wait_up_to(
    h: &mut Harness<'static, App>,
    budget: Duration,
    what: &str,
    done: impl Fn(&App) -> bool,
) {
    let start = Instant::now();
    while !done(h.state()) {
        assert!(
            start.elapsed() < budget,
            "timed out waiting for {what}, {:?}",
            h.state().player.take_error()
        );
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
}

/// Gives covers time to load and animations time to end.
fn settle(h: &mut Harness<'static, App>) {
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(15));
        h.step();
    }
}

fn shot(h: &mut Harness<'static, App>, name: &str) {
    settle(h);
    if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
        let path = PathBuf::from(dir).join(format!("{name}.png"));
        h.render().unwrap().save(path).unwrap();
    }
}

fn click(h: &mut Harness<'static, App>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// The name on top of the settings that goes to a part, which has the same name.
fn go_to(h: &mut Harness<'static, App>, part: &str) {
    h.get_by_role_and_label(eframe::egui::accesskit::Role::Button, part)
        .click();
    settle(h);
    settle(h);
}

/// The page opens with a search for speakers. What it finds, or the note that it found none,
/// moves everything below, so a click aimed before it ends could land on something else.
fn open_settings(h: &mut Harness<'static, App>) {
    click(h, "Ajustes");
    wait(h, "the speakers", |a| !a.speakers.searching());
    settle(h);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn a_listening_session() {
    let mut h = open("ui", false);
    shot(&mut h, "1-home");

    click(&mut h, "Álbuns");
    shot(&mut h, "2-albums");

    let title = h.state().lib.albums[0].title.clone();
    click(&mut h, &format!("Abrir {title}"));
    click(&mut h, "Aleatório");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    assert!(h.state().player.path().is_some());
    shot(&mut h, "3-album-playing");

    // Seeking lands where asked and goes on from there.
    h.state().player.seek(12.0);
    wait(&mut h, "the seek", |a| a.player.position() > 12.2);
    assert!(h.state().player.position() < 16.0);

    // Pause holds the position.
    h.key_press(Key::Space);
    settle(&mut h);
    let at = h.state().player.position();
    std::thread::sleep(Duration::from_millis(400));
    assert!(!h.state().player.is_playing());
    assert!((h.state().player.position() - at).abs() < 0.05);
    h.key_press(Key::Space);
    wait(&mut h, "resuming", |a| a.player.position() > at + 0.2);

    let before = h.state().player.current().unwrap().uid;
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowRight);
    wait(&mut h, "the next track", |a| {
        a.player.current().unwrap().uid != before
    });

    click(&mut h, "Fila");
    shot(&mut h, "4-queue");
    click(&mut h, "Fechar a fila");

    click(&mut h, "Detalhes da qualidade");
    shot(&mut h, "5-quality");
    // Shared mode at volume zero: the file, the volume, the mixer and the device.
    for stage in ["Fonte", "Mixer do Windows", "Saída"] {
        h.get_by_label(stage);
    }
    h.get_by_label("0%, sem som");
    h.get_by_label("O som é alterado em 2 etapas");
    h.set_size([820.0, 640.0].into());
    for id in ["paper", "oled"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        settle(&mut h);
        if h.query_by_label("Fonte").is_none() {
            click(&mut h, "Detalhes da qualidade");
        }
        shot(&mut h, &format!("5-quality-{id}-820"));
    }
    h.key_press(Key::Escape);
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
    h.set_size([1240.0, 800.0].into());
    settle(&mut h);

    h.state_mut().search = "nara".into();
    shot(&mut h, "6-search");
    h.state_mut().search.clear();

    click(&mut h, "Nova playlist");
    h.event(eframe::egui::Event::Text("Para dirigir".into()));
    settle(&mut h);
    click(&mut h, "Criar playlist");
    assert_eq!(h.state().settings.playlists[0].name, "Para dirigir");
    shot(&mut h, "7-playlist");

    click(&mut h, "Artistas");
    shot(&mut h, "8-artists");
    click(&mut h, "Faixas");
    shot(&mut h, "9-tracks");
    click(&mut h, "Streaming");
    let empty = !h.state().desks[0].ready();
    assert!(empty, "an empty form must not be sent");
    shot(&mut h, "12-qobuz");
    let (desk, signed) = crate::qobuz::tests::sample();
    h.state_mut().desks[0] = desk;
    shot(&mut h, "14-qobuz-albums");
    h.state_mut().desks[0].tab = crate::streaming::Tab::Songs;
    shot(&mut h, "15-qobuz-tracks");
    click(&mut h, "Tidal");
    shot(&mut h, "16-tidal");
    drop(signed);
    click(&mut h, "Ajustes");
    shot(&mut h, "10-settings");
    h.state().player.pause();

    h.set_size([820.0, 640.0].into());
    settle(&mut h);
    click(&mut h, "Início");
    shot(&mut h, "11-small");
}

/// Closing and opening again must land on the same second of the same track, in silence.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_queue_survives_a_restart() {
    let mut h = open("restart", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    h.state().player.play(tracks.clone(), 1);
    h.state().player.seek(9.0);
    wait(&mut h, "playback", |a| a.player.position() > 9.5);
    h.state().player.pause();
    settle(&mut h);
    let at = h.state().player.position();
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);

    let mut h = launch(Store::at(temp("restart")));
    let player = &h.state().player;
    assert!(!player.is_playing(), "it started playing by itself");
    assert_eq!(player.current().unwrap().track.id, tracks[1].id);
    assert_eq!(player.entries().len(), tracks.len());
    assert!((player.position() - at).abs() < 0.05);
    shot(&mut h, "13-restored");
    h.key_press(Key::Space);
    wait(&mut h, "resuming", |a| a.player.position() > at + 0.3);
    assert!(h.state().player.position() < at + 3.0);
    h.state().player.pause();
}

/// From a track to the ones that sound like it, by the three ways to ask.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_same_vibe() {
    let mut h = open("vibe", false);
    measured(&mut h);
    let tracks = h.state().lib.tracks.clone();
    h.state().player.play(tracks.clone(), 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    settle(&mut h);
    click(&mut h, "Músicas na mesma vibe");
    assert_eq!(h.state().view, crate::app::View::Vibe);
    shot(&mut h, "21-vibe");
    // The base is not recommended, and playing uses the list.
    click(&mut h, "Faixas");
    click(&mut h, "Mesma vibe");
    h.state().player.set_shuffle(true);
    // The player bar has one too, which comes first.
    h.get_all_by_label("Tocar").last().unwrap().click();
    settle(&mut h);
    let queue = h.state().player.entries();
    assert!(queue.len() > 3 && queue.iter().all(|e| e.track.id != tracks[0].id));
    // In the order of the list, although shuffle was on.
    let state = h.state();
    let list = state.sounds.similar(&state.lib, &tracks[0], 40, 0);
    assert!(queue.iter().map(|e| &e.track).eq(list.iter()));
    h.state().player.pause();

    h.ctx
        .memory_mut(|m| m.request_focus(eframe::egui::Id::unique("vibe-search")));
    h.event(eframe::egui::Event::Text("goiab".into()));
    shot(&mut h, "22-vibe-search");
    click(&mut h, "Escolher Goiabeira");
    shot(&mut h, "23-vibe-chosen");
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "24-vibe-small");
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);
    // Nothing is measured twice, once what was saved is read.
    let mut h = launch(Store::at(temp("vibe")));
    wait(&mut h, "the saved measures", |a| a.sounds.missing() == 0);
    assert_eq!(
        (h.state().sounds.missing(), h.state().sounds.measured()),
        (0, 0)
    );
}

/// The page changes the sound that is playing, and the choice is still there after a restart.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_internet_tells_about_an_album_and_an_artist() {
    use crate::about::{Article, Facts, Review, Subject, plant};
    let mut h = open("about", false);
    let lib = h.state().lib.clone();
    let album = &lib.albums[0];
    let article = Article {
        text: "Um disco de mentira gravado em uma sala vazia. ".repeat(20),
        link: "https://pt.wikipedia.org/wiki/Mentira".into(),
        english: false,
    };
    let facts = Facts {
        article: Some(article.clone()),
        credits: vec![
            ("Voz".into(), vec!["Ana Lia".into()]),
            ("Produção".into(), vec!["Téo".into(), "Bia Souza".into()]),
        ],
        label: "Selo Azul".into(),
        reviews: vec![Review {
            text: "Vale cada minuto, do começo ao fim. ".repeat(20),
            by: "Rui".into(),
            stars: Some(4.0),
            link: "https://critiquebrainz.org/review/1".into(),
            license: "CC BY-SA 3.0".into(),
        }],
        link: "https://musicbrainz.org/release-group/1".into(),
    };
    let dir = h.state().data_dir();
    plant(&dir, &Subject::album(album), &facts);
    let person = Subject::Artist(album.artist.clone());
    let bio = Facts {
        article: Some(article),
        ..Facts::default()
    };
    plant(&dir, &person, &bio);
    h.set_size([1240.0, 1400.0].into());
    settle(&mut h);
    click(&mut h, "Álbuns");
    let go = crate::app::View::Album(album.cover_key().clone());
    h.state_mut().actions.push(crate::app::Action::Go(go));
    settle(&mut h);
    shot(&mut h, "102-about-off");
    click(&mut h, "Buscar na internet");
    assert!(h.state().settings.online_about);
    wait(&mut h, "what was kept", |a| a.about.is_there());
    shot(&mut h, "102-about-album");
    click(&mut h, "Ler mais");
    assert!(h.query_by_label("Ler mais").is_none());
    let go = crate::app::View::Artist(album.artist.clone());
    h.state_mut().actions.push(crate::app::Action::Go(go));
    settle(&mut h);
    wait(&mut h, "the biography", |a| a.about.is_there());
    shot(&mut h, "102-about-artist");
    assert!(h.query_by_label("Resenhas").is_none());
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_equalizer_page() {
    let mut h = open("equalizer", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    h.state().player.play(tracks, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    click(&mut h, "Equalizador");
    shot(&mut h, "27-eq-flat");
    click(&mut h, "Sensação");
    let voice = "voz: de mais para trás a mais na frente";
    let at = h.get_by_label(voice).rect().right_center() - eframe::egui::vec2(12.0, 0.0);
    h.hover_at(at);
    h.step();
    h.drag_at(at);
    h.step();
    h.drop_at(at);
    settle(&mut h);
    let e = h.state().settings.equalizer.clone();
    assert!(e.on && e.is_active() && e.feel[2] > 0.9);
    shot(&mut h, "27-eq-feel");
    click(&mut h, "Zerar a sensação");
    assert!(!h.state().settings.equalizer.is_active());
    click(&mut h, "Gráfico");
    click(&mut h, "Trap");
    let e = h.state().settings.equalizer.clone();
    assert!(e.on && e.is_active() && e.bands[0] == 7.0);
    shot(&mut h, "28-eq-trap");
    // A click near the top of a band raises it.
    let band = h.get_by_label("Faixa de 1k Hz").rect();
    let at = band.center_top() + eframe::egui::vec2(0.0, 20.0);
    h.hover_at(at);
    h.step();
    h.drag_at(at);
    h.step();
    h.drop_at(at);
    settle(&mut h);
    let raised = h.state().settings.equalizer.bands[5];
    assert!(raised > 9.0, "{raised}");
    h.get_all_by_label("Balanço").last().unwrap().scroll_to_me();
    settle(&mut h);
    let slider = h.get_all_by_label("Balanço").last().unwrap().rect();
    let at = slider.right_center() - eframe::egui::vec2(60.0, 0.0);
    h.hover_at(at);
    h.step();
    h.drag_at(at);
    h.step();
    h.drop_at(at);
    settle(&mut h);
    assert!(h.state().settings.equalizer.balance > 0.5);
    h.get_by_label("Padrão").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Padrão");
    assert_eq!(h.state().settings.equalizer.crossfeed, Crossfeed::Normal);
    shot(&mut h, "29-eq-custom");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "29-eq-custom-paper");
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
    // The signal path names both, in the order the sound goes through them.
    click(&mut h, "Detalhes da qualidade");
    let eq = h.get_by_label("Equalizador / Balanço").rect().top();
    assert!(eq < h.get_by_label("Crossfeed (Padrão)").rect().top());
    shot(&mut h, "29-eq-quality");
    click(&mut h, "Detalhes da qualidade");
    // It goes on playing through all of it.
    let before = h.state().player.position();
    wait(&mut h, "more playback", |a| {
        a.player.position() > before + 0.5
    });
    h.state().player.pause();
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "30-eq-small");
    click(&mut h, "Ajustes");
    shot(&mut h, "31-settings-small");
    let chosen = h.state().settings.equalizer.clone();
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);
    let h = launch(Store::at(temp("equalizer")));
    assert_eq!(h.state().settings.equalizer, chosen);
}

/// The filter, the dither, the loudness and the speakers, without playing anything.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_last_steps_of_the_sound() {
    let mut h = open("last-steps", false);
    h.set_size([1240.0, 2000.0].into());
    settle(&mut h);
    click(&mut h, "Equalizador");
    click(&mut h, "Reforçar graves e agudos em volume baixo");
    click(
        &mut h,
        "Trocar sozinho quando eu mudar de fone, caixa ou DAC",
    );
    click(&mut h, "Mandar os graves para um subwoofer");
    settle(&mut h);
    shot(&mut h, "98-last-steps");
    let settings = h.state().settings.clone();
    assert!(settings.shaping.loudness.on && settings.shaping.speakers.sub);
    assert!(settings.own_equalizers && settings.equalizers.len() == 1);
    open_settings(&mut h);
    h.set_size([1240.0, 3600.0].into());
    settle(&mut h);
    click(&mut h, "Corte suave");
    click(&mut h, "Noise shaping");
    shot(&mut h, "99-filter");
    let chosen = h.state().settings.shaping.clone();
    assert_eq!(chosen.cut, crate::resample::Cut::Soft);
    assert_eq!(h.state().player.shaping(), chosen);
}

/// The form of the servers, and what it says when nobody answers. Nothing leaves this computer.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn a_server_that_does_not_answer() {
    let mut h = open("servers", false);
    h.set_size([1240.0, 2400.0].into());
    settle(&mut h);
    open_settings(&mut h);
    click(&mut h, "Adicionar servidor");
    for (label, text) in [
        ("Endereço do servidor", "127.0.0.1:9"),
        ("Usuário do servidor", "ana"),
        ("Senha do servidor", "segredo"),
    ] {
        h.get_by_label(label).focus();
        settle(&mut h);
        h.get_by_label(label).type_text(text);
        settle(&mut h);
    }
    shot(&mut h, "100-server-form");
    click(&mut h, "Conectar");
    let start = Instant::now();
    while !matches!(h.state().servers.adding(), Some(Err(_))) {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    settle(&mut h);
    h.get_by_label_contains("O servidor não respondeu");
    shot(&mut h, "101-server-silent");
    assert!(h.state().servers.list().is_empty());
}

/// An AutoEQ profile comes in through the import button, and the filters can be changed.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_parametric_equalizer() {
    use crate::eq::{Kind, Mode};
    let mut h = open("parametric", false);
    click(&mut h, "Equalizador");
    click(&mut h, "Paramétrico");
    assert_eq!(h.state().settings.equalizer.mode, Mode::Parametric);
    h.get_by_label("Nenhum perfil importado");
    shot(&mut h, "32-peq-empty");

    let dir = temp("autoeq");
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("notas.txt");
    std::fs::write(&bad, "nada de filtros aqui").unwrap();
    h.state_mut().profile.fake = Some(bad);
    click(&mut h, "Importar perfil AutoEQ…");
    assert!(h.state().settings.equalizer.parametric.filters.is_empty());
    assert!(h.state().settings.equalizer.is_flat());
    h.get_by_label("“notas” não parece um perfil do AutoEQ. Escolha o arquivo ParametricEQ.txt.");

    let file = dir.join("Sennheiser HD 600 ParametricEQ.txt");
    let text = "Preamp: -6.2 dB\n\
        Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\n\
        Filter 2: ON PK Fc 180 Hz Gain -3.1 dB Q 0.53\n\
        Filter 3: OFF PK Fc 3000 Hz Gain 4.0 dB Q 2.00\n\
        Filter 4: ON PK Fc 1446 Hz Gain 2.4 dB Q 1.85\n\
        Filter 5: ON HSC Fc 10000 Hz Gain -2.0 dB Q 0.70\n";
    std::fs::write(&file, text).unwrap();
    h.state_mut().profile.fake = Some(file);
    click(&mut h, "Importar perfil AutoEQ…");
    let e = h.state().settings.equalizer.clone();
    assert_eq!(e.parametric.name, "Sennheiser HD 600");
    assert_eq!(e.parametric.preamp, -6.2);
    assert_eq!(e.parametric.filters.len(), 4);
    assert!(e.on && e.is_active());
    h.get_by_label("Sennheiser HD 600");
    shot(&mut h, "33-peq-profile");

    click(&mut h, "Remover o filtro 2");
    let kinds: Vec<Kind> = (h.state().settings.equalizer.parametric.filters.iter())
        .map(|f| f.kind)
        .collect();
    assert_eq!(kinds, [Kind::LowShelf, Kind::Peak, Kind::HighShelf]);
    click(&mut h, "Adicionar filtro");
    assert_eq!(h.state().settings.equalizer.parametric.filters.len(), 4);

    // The bands wait in the other mode, and the filters come back.
    click(&mut h, "Gráfico");
    click(&mut h, "Trap");
    assert_eq!(h.state().settings.equalizer.bands[0], 7.0);
    click(&mut h, "Paramétrico");
    // The crossfeed is the same in both modes, and comes back with the filters.
    h.get_by_label("Suave").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Suave");
    shot(&mut h, "33-peq-crossfeed");
    let chosen = h.state().settings.equalizer.clone();
    assert_eq!(chosen.parametric.filters.len(), 4);
    assert_eq!(chosen.crossfeed, Crossfeed::Soft);

    h.set_size([820.0, 640.0].into());
    shot(&mut h, "34-peq-small");
    for id in ["paper", "oled"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        shot(&mut h, &format!("35-peq-{id}-820"));
    }
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);
    let h = launch(Store::at(temp("parametric")));
    assert_eq!(h.state().settings.equalizer, chosen);
}

/// One track is enough: similar ones follow by themselves.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_music_goes_on() {
    let mut h = open("radio", false);
    measured(&mut h);
    click(&mut h, "Ajustes");
    go_to(&mut h, "Reprodução");
    click(&mut h, "Músicas parecidas");
    assert_eq!(h.state().settings.ending(), crate::onward::AtEnd::Similar);
    shot(&mut h, "25-radio-settings");
    h.state_mut().search = "neblina".into();
    settle(&mut h);
    click(&mut h, "Tocar Neblina");
    wait(&mut h, "the next tracks", |a| a.player.entries().len() > 1);
    h.state_mut().search.clear();
    let first = h.state().player.entries();
    assert_eq!((first.len(), &*first[0].track.title), (11, "Neblina"));
    assert!(!first[0].auto && first[1..].iter().all(|e| e.auto));

    // What the listener adds comes first.
    let mine = first[1].track.clone();
    h.state().player.enqueue(vec![mine.clone()]);
    assert_eq!(h.state().player.entries()[1].track, mine);
    assert_eq!(h.state().player.entries().len(), 11, "it is there twice");
    click(&mut h, "Fila");
    shot(&mut h, "26-radio-queue");

    // The first track really runs into the next one, and near the end more are added.
    h.state().player.seek(first[0].track.seconds - 1.0);
    let uid = first[0].uid;
    wait(&mut h, "the next track", |a| {
        a.player.current().unwrap().uid != uid && a.player.position() > 0.3
    });
    let last = h.state().player.entries().last().unwrap().uid;
    h.state().player.play_entry(last);
    wait(&mut h, "more tracks", |a| a.player.entries().len() > 11);
    let songs: std::collections::HashSet<_> = (h.state().player.entries().iter())
        .map(|e| e.track.id.clone())
        .collect();
    assert_eq!(
        songs.len(),
        h.state().player.entries().len(),
        "a song came twice"
    );

    // An emptied queue stays empty.
    click(&mut h, "Esvaziar a fila");
    for _ in 0..3 {
        settle(&mut h);
    }
    assert_eq!(h.state().player.entries().len(), 1);
    h.state().player.pause();
}

/// Choosing a theme changes the app at once, and it is still there after a restart.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn every_theme_on_screen() {
    let mut h = open("themes", false);
    let tracks = h.state().lib.tracks.clone();
    h.state().player.enqueue(tracks.clone());
    h.state_mut().listens = tracks
        .iter()
        .map(|t| {
            let mut listen = crate::listens::Listen::new(t, 1_765_000_000);
            listen.heard = 100.0;
            listen
        })
        .collect();
    click(&mut h, "Ajustes");
    click(&mut h, "Tocar");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    h.state().player.pause();
    for t in &crate::theme::THEMES {
        click(&mut h, &format!("Tema {}", t.name));
        assert_eq!(crate::theme::theme().id, t.id);
        shot(&mut h, &format!("20-{}-settings", t.id));
        click(&mut h, "Início");
        shot(&mut h, &format!("20-{}-home", t.id));
        click(&mut h, "Faixas");
        shot(&mut h, &format!("20-{}-tracks", t.id));
        click(&mut h, "Retrospectiva");
        click(&mut h, "Tudo");
        shot(&mut h, &format!("20-{}-minutes", t.id));
        click(&mut h, "Cartão 3");
        shot(&mut h, &format!("20-{}-recap", t.id));
        click(&mut h, "Ajustes");
    }
    click(&mut h, "Tema Neon");
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);
    crate::theme::choose("");
    drop(launch(Store::at(temp("themes"))));
    assert_eq!(crate::theme::theme().id, "neon");
    crate::theme::choose("");
}

/// Clicks and collects what the app asked of the window meanwhile.
fn commands_after_click(h: &mut Harness<'static, App>, label: &str) -> Vec<ViewportCommand> {
    h.get_by_label(label).click();
    let mut sent = Vec::new();
    for _ in 0..4 {
        h.step();
        sent.extend(
            h.output().viewport_output[&ViewportId::ROOT]
                .commands
                .clone(),
        );
    }
    sent
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_mini_player_and_back() {
    let mut h = open("mini", false);
    let tracks = h.state().lib.tracks.clone();
    h.state().player.enqueue(tracks);
    click(&mut h, "Tocar");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    h.state().player.pause();

    let sent = commands_after_click(&mut h, "Mini player");
    assert!(h.state().mini.on);
    for wanted in [
        ViewportCommand::Decorations(false),
        ViewportCommand::InnerSize(crate::mini::COMPACT),
        ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop),
    ] {
        assert!(sent.contains(&wanted), "{wanted:?} in {sent:?}");
    }
    for t in ["sixhz", "paper", "oled"] {
        crate::theme::choose(t);
        install_theme(&h.ctx);
        shot(&mut h, &format!("70-mini-{t}"));
    }
    // The keys still work.
    h.key_press(Key::Space);
    wait(&mut h, "playing", |a| a.player.is_playing());

    let sent = commands_after_click(&mut h, "Mostrar a capa grande");
    assert!(sent.contains(&ViewportCommand::InnerSize(crate::mini::EXPANDED)));
    for t in ["sixhz", "paper", "oled"] {
        crate::theme::choose(t);
        install_theme(&h.ctx);
        shot(&mut h, &format!("71-mini-big-{t}"));
    }
    h.state().player.pause();
    crate::theme::choose("");
    install_theme(&h.ctx);

    let sent = commands_after_click(&mut h, "Voltar à janela completa");
    assert!(!h.state().mini.on);
    let usual = eframe::egui::Vec2::from(crate::window::USUAL);
    for wanted in [
        ViewportCommand::WindowLevel(WindowLevel::Normal),
        ViewportCommand::Decorations(true),
        ViewportCommand::InnerSize(usual),
    ] {
        assert!(sent.contains(&wanted), "{wanted:?} in {sent:?}");
    }
    assert!(h.state().settings.mini.expanded);
    // The shortcut goes there too, and the full window is as it was.
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::M);
    settle(&mut h);
    assert!(h.state().mini.on);
    assert_eq!(
        h.state().player.volume(),
        0.0,
        "and it did not touch the sound"
    );
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::M);
    settle(&mut h);
    assert!(!h.state().mini.on);
    assert_eq!(h.state().settings.window, crate::window::Place::default());
    shot(&mut h, "72-mini-back");
}

/// Only the seconds that were heard are counted, and they are there after a restart.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn what_is_heard_is_remembered() {
    let mut h = open("heard", false);
    click(&mut h, "Retrospectiva");
    shot(&mut h, "16-recap-empty");
    let tracks = h.state().lib.albums[0].tracks.clone();
    h.state().player.play(tracks.clone(), 0);
    wait(&mut h, "playback", |a| a.player.position() > 3.0);
    // Ten seconds further: they are skipped, not heard.
    h.state().player.seek(13.0);
    wait(&mut h, "more playback", |a| a.player.position() > 16.0);
    assert!(h.state().listens.is_empty());
    h.state().player.next();
    wait(&mut h, "the listen", |a| !a.listens.is_empty());
    let heard = h.state().listens[0].heard;
    assert!((5.5..7.5).contains(&heard), "heard {heard}");
    wait(&mut h, "the second track", |a| a.player.position() > 5.5);
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);

    let h = launch(Store::at(temp("heard")));
    let titles: Vec<&str> = h.state().listens.iter().map(|l| &*l.title).collect();
    assert_eq!(titles, [&*tracks[0].title, &*tracks[1].title]);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_recap_cards() {
    let mut h = open("recap", false);
    let lib = h.state().lib.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Forty days of music, mostly at night, with favourites.
    let mut listens = Vec::new();
    for i in 0..900u64 {
        let n = (i * i + 3 * i) as usize % (lib.tracks.len() * 2);
        let t = &lib.tracks[if n < lib.tracks.len() { n } else { n % 7 }];
        let hour = [20, 21, 22, 22, 23, 8, 13, 0][(i % 8) as usize];
        let at = now - (i % 40) * 86_400 - now % 86_400 + hour * 3600;
        let mut listen = crate::listens::Listen::new(t, at.min(now));
        listen.heard = 60.0 + (i % 5) as f64 * 40.0;
        listens.push(listen);
    }
    h.state_mut().listens = listens;
    click(&mut h, "Retrospectiva");
    for i in 1..=7 {
        shot(&mut h, &format!("17-recap-{i}"));
        if i < 7 {
            click(&mut h, "Próximo cartão");
        }
    }
    h.key_press(Key::ArrowLeft);
    settle(&mut h);
    click(&mut h, "Cartão 3");
    click(&mut h, "Criar playlist");
    h.key_press(Key::Escape);
    settle(&mut h);
    h.set_size([820.0, 640.0].into());
    settle(&mut h);
    for i in 1..=7 {
        click(&mut h, &format!("Cartão {i}"));
        shot(&mut h, &format!("18-recap-small-{i}"));
    }
    click(&mut h, "Este mês");
    shot(&mut h, "19-recap-month");
    // The whole of it in one picture.
    click(&mut h, "Salvar em imagem");
    let start = Instant::now();
    while !shown(&h, "Salvar imagem") {
        assert!(start.elapsed() < Duration::from_secs(60), "no card");
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    shot(&mut h, "19-recap-picture");
}

/// Nothing plays here, and the keys stay off, because Windows would take them from the listener.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn a_rule_of_the_listener_the_effect_and_the_game_mode() {
    let mut h = open("own-rule", false);
    let all = h.state().lib.tracks.len();
    click(&mut h, "Automáticas");
    shot(&mut h, "100-smart");
    click(&mut h, "Criar com a minha regra");
    assert_eq!(h.state().view, crate::app::View::Own(0));
    shot(&mut h, "101-rule");
    click(&mut h, "Nunca ouvi");
    click(&mut h, "Mais tocadas");
    let rule = h.state().settings.rules[0].clone();
    assert_eq!(rule.plays, Some(0));
    h.set_size([820.0, 640.0].into());
    settle(&mut h);
    h.get_by_label("Maiores notas").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Maiores notas");
    shot(&mut h, "102-rule-small");
    click(&mut h, "Mais tocadas");
    h.set_size([1240.0, 800.0].into());
    settle(&mut h);
    click(&mut h, "Pronto");
    shot(&mut h, "103-rule-done");
    click(&mut h, "Excluir");
    assert!(h.state().settings.rules.is_empty());
    assert_eq!(h.state().view, crate::app::View::Smart(None));
    click(&mut h, "Desfazer");
    assert_eq!(h.state().settings.rules, [rule]);
    click(&mut h, "Automáticas");
    click(&mut h, "Todas as músicas");
    shot(&mut h, "104-all");
    assert_eq!(h.state().lib.tracks.len(), all);

    click(&mut h, "Equalizador");
    h.get_by_label("Super slowed").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Super slowed");
    let effect = h.state().settings.effect;
    assert_eq!((effect.speed, effect.reverb), (75, 60));
    shot(&mut h, "105-effect");
    wait(&mut h, "the effect", |a| a.player.effect() == effect);

    open_settings(&mut h);
    go_to(&mut h, "Reprodução");
    let name = "Abaixar a música quando alguém falar no Discord";
    h.get_by_label(name).scroll_to_me();
    settle(&mut h);
    click(&mut h, name);
    assert!(h.state().settings.game.on);
    shot(&mut h, "106-game");
    go_to(&mut h, "Atalhos");
    shot(&mut h, "107-hotkeys");
    assert!(!h.state().settings.hotkeys.on);

    // The basic mode has none of these, and forgets none.
    go_to(&mut h, "Geral");
    click(&mut h, "Básico");
    wait(&mut h, "no effect", |a| !a.player.effect().is_on());
    assert!(!shown(&h, "Minha regra") && !shown(&h, "Modo jogo"));
    click(&mut h, "Avançado");
    wait(&mut h, "the effect again", |a| a.player.effect() == effect);
    assert!(shown(&h, "Minha regra"));
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn quality_filters_show_their_counts() {
    use crate::library::Grade;
    let mut h = open("grades", false);
    let lib = h.state().lib.clone();
    let tracks = |g| lib.tracks.iter().filter(|t| t.grade() == g).count();
    let albums = |g| lib.albums.iter().filter(|a| a.grade() == Some(g)).count();
    let lossy = tracks(Grade::Lossy);
    assert!(lossy > 0, "the demo needs a lossy file");
    click(&mut h, "Faixas");
    h.get_by_label(&format!("Todas {}", lib.tracks.len()));
    h.get_by_label(&format!("Alta resolução {}", tracks(Grade::HiRes)));
    click(&mut h, &format!("Com perdas {lossy}"));
    click(&mut h, "Aleatório");
    // Playing a filtered list queues only what it shows.
    let queued = h.state().player.entries();
    assert_eq!(queued.len(), lossy);
    assert!(queued.iter().all(|e| e.track.grade() == Grade::Lossy));
    h.state().player.pause();
    shot(&mut h, "50-tracks-lossy");

    click(&mut h, "Álbuns");
    h.get_by_label(&format!("Todas {}", lib.albums.len()));
    if albums(Grade::Lossy) > 0 {
        click(&mut h, &format!("Com perdas {}", albums(Grade::Lossy)));
    }
    shot(&mut h, "51-albums-lossy");
    click(&mut h, &format!("Todas {}", lib.albums.len()));
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "52-albums-820");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "53-albums-paper-820");
    click(&mut h, "Faixas");
    // The choice stays while the app runs.
    h.get_by_label(&format!("Com perdas {lossy}"));
    shot(&mut h, "54-tracks-paper-820");
    crate::theme::choose("");
}

fn row_name(t: &crate::library::Track) -> String {
    format!("{}, {}", t.title, t.artist)
}

/// Sorting by a column, playing what is shown, the keyboard on the rows, and what search finds.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn track_lists_sort_and_answer_the_keyboard() {
    let mut h = open("sorting", false);
    h.state().player.set_shuffle(false);
    click(&mut h, "Faixas");
    click(&mut h, "Ordenar por título");
    click(&mut h, "Ordenar por título, em ordem crescente");
    h.get_by_label("Ordenar por título, em ordem decrescente");
    shot(&mut h, "40-tracks-by-title");
    // The player bar has a "Tocar" too, which comes first.
    h.get_all_by_label("Tocar").last().unwrap().click();
    settle(&mut h);
    let fold = |t: &str| crate::library::fold(t);
    let queue: Vec<String> = (h.state().player.entries().iter())
        .map(|e| fold(&e.track.title))
        .collect();
    let mut shown = queue.clone();
    shown.sort_by(|a, b| b.cmp(a));
    assert_eq!((queue.len(), &queue), (h.state().lib.tracks.len(), &shown));
    h.state().player.pause();

    click(&mut h, "Ordenar por posição");
    let tracks = h.state().lib.tracks.clone();
    h.get_by_label(&row_name(&tracks[0])).focus();
    settle(&mut h);
    h.key_press(Key::ArrowDown);
    settle(&mut h);
    assert!(h.get_by_label(&row_name(&tracks[1])).is_focused());
    h.key_press(Key::Enter);
    wait(&mut h, "playback", |a| a.player.is_playing());
    let playing = h.state().player.current().unwrap().track.id.clone();
    assert_eq!(playing, tracks[1].id);
    h.state().player.pause();
    shot(&mut h, "41-tracks-keyboard");

    // A name cut short is shown whole under the pointer.
    click(&mut h, "Álbuns");
    let long = (h.state().lib.albums.iter())
        .map(|a| a.title.clone())
        .max_by_key(|t| t.len())
        .unwrap();
    let tile = h.get_by_label(&format!("Abrir {long}")).rect();
    h.hover_at(tile.left_bottom() + eframe::egui::vec2(30.0, -33.0));
    std::thread::sleep(Duration::from_millis(700));
    settle(&mut h);
    assert!(h.query_by_value(&long).is_some(), "no tooltip");
    shot(&mut h, "42-whole-name");
    click(&mut h, "Ano");
    shot(&mut h, "43-albums-by-year");

    h.state_mut().search = "a".into();
    settle(&mut h);
    assert!(h.query_by_label("Lia Monteverde").is_some());
    shot(&mut h, "44-search");
    click(&mut h, "Ver todos os álbuns");
    let lib = h.state().lib.clone();
    for album in &lib.albums {
        h.get_by_label(&format!("Abrir {}", album.title));
    }
    click(&mut h, "Lia Monteverde");
    assert_eq!(
        h.state().view,
        crate::app::View::Artist("Lia Monteverde".into())
    );
    h.state_mut().search = "zzz".into();
    settle(&mut h);
    assert!(h.query_by_value("Nada encontrado para “zzz”").is_some());
    shot(&mut h, "45-search-nothing");
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn a_playlist_is_put_in_order() {
    let mut h = open("playlist-order", false);
    let tracks = h.state().lib.tracks[..4].to_vec();
    let ids: Vec<_> = tracks.iter().map(|t| t.id.clone()).collect();
    h.state_mut()
        .settings
        .playlists
        .push(crate::store::Playlist {
            name: "Viagem".into(),
            tracks: ids.clone(),
            ..Default::default()
        });
    settle(&mut h);
    click(&mut h, "Viagem");
    h.get_by_label("Renomear");
    // The first is the page's own menu.
    h.get_all_by_label("Mais opções").nth(1).unwrap().click();
    settle(&mut h);
    shot(&mut h, "46-playlist-menu");
    click(&mut h, "Mover para baixo");
    let order = |h: &Harness<'static, App>| h.state().settings.playlists[0].tracks.clone();
    assert_eq!(
        order(&h),
        [&ids[1], &ids[0], &ids[2], &ids[3]].map(Clone::clone)
    );

    // The first row, let go just below the third.
    let from = h.get_by_label(&row_name(&tracks[1])).rect().center();
    let to =
        h.get_by_label(&row_name(&tracks[2])).rect().center_bottom() - eframe::egui::vec2(0.0, 2.0);
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    for i in 1..=10 {
        h.hover_at(from.lerp(to, i as f32 / 10.0));
        h.step();
    }
    shot(&mut h, "47-playlist-dragging");
    h.drop_at(to);
    settle(&mut h);
    assert_eq!(
        order(&h),
        [&ids[0], &ids[2], &ids[1], &ids[3]].map(Clone::clone)
    );
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_artist_page_and_the_settings() {
    let mut h = open("artist-page", false);
    let lib = h.state().lib.clone();
    let named = |title: &str| lib.tracks.iter().find(|t| t.title == title).unwrap();
    h.state_mut().listens = ["Neblina", "Casaco", "Neblina"]
        .map(|title| {
            let mut listen = crate::listens::Listen::new(named(title), 1_765_000_000);
            listen.heard = 100.0;
            listen
        })
        .to_vec();
    click(&mut h, "Artistas");
    click(&mut h, "Lia Monteverde");
    assert!(h.query_by_label(&row_name(named("Neblina"))).is_some());
    assert!(
        h.query_by_label(&row_name(named("Folha em Branco")))
            .is_none()
    );
    shot(&mut h, "48-artist");
    // The name of an artist in a list leads to their page.
    click(&mut h, "Faixas");
    let other = lib.tracks[8].artist.clone();
    let link = format!("Ir para o artista {other}");
    h.get_all_by_label(&link).next().unwrap().click();
    settle(&mut h);
    assert_eq!(h.state().view, crate::app::View::Artist(other));

    open_settings(&mut h);
    click(&mut h, "125%");
    assert_eq!(h.state().settings.zoom, 1.25);
    shot(&mut h, "49-settings-larger");
    click(&mut h, "100%");
    h.get_by_label("Sempre 96 kHz").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Sempre 96 kHz");
    assert_eq!(h.state().settings.out_rate, Some(96_000));
    shot(&mut h, "49-settings-rate");
    h.get_by_label("Até 384 kHz").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Até 384 kHz");
    let settings = &h.state().settings;
    assert_eq!(settings.aim(), crate::output::Aim::Up(384_000));
    assert_eq!(settings.out_rate, None, "one takes the place of the other");
    shot(&mut h, "49-settings-upsampling");
    click(&mut h, "Original (recomendado)");
    assert_eq!(h.state().settings.aim(), crate::output::Aim::Own);
    h.get_by_label("Arquivos DSD").scroll_to_me();
    settle(&mut h);
    click(&mut h, "DoP");
    assert_eq!(h.state().settings.dsd, crate::dsd::Way::Dop);
    shot(&mut h, "49-settings-dsd");
    h.get_by_label("Por álbum").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Por álbum");
    assert_eq!(h.state().settings.leveling, Leveling::Album);
    shot(&mut h, "49-settings-leveling");
    click(&mut h, "Desligado");
    assert_eq!(h.state().settings.leveling, Leveling::Off);
    let broken = PathBuf::from(std::env::var_os("SIXHZ_DEMO").unwrap()).join("Quebrado.flac");
    h.state_mut().unreadable = vec![(broken, "o arquivo está danificado".into())];
    settle(&mut h);
    h.get_by_label("Mostrar Quebrado.flac no Explorer");
    shot(&mut h, "50-settings-unreadable");
    h.get_by_label("Licenças").scroll_to_me();
    shot(&mut h, "51-settings-about");
    click(&mut h, "Licenças");
    shot(&mut h, "52-licenses");
    click(&mut h, "Fechar");
    assert!(h.query_by_label("Fechar").is_none());
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_settings_are_in_parts_and_discord_needs_no_id() {
    let mut h = open("discord", false);
    open_settings(&mut h);
    shot(&mut h, "61-settings-top");
    // The names on top go to each part.
    go_to(&mut h, "Internet e conexões");
    shot(&mut h, "61-settings-internet");
    click(&mut h, "Mostrar no Discord o que estou ouvindo");
    assert!(h.state().settings.discord.on);
    let cover = "Mostrar a capa (busca a capa no Deezer ou Apple Music)";
    assert!(h.state().settings.discord.cover, "on by default");
    click(&mut h, cover);
    assert!(!h.state().settings.discord.cover);
    click(&mut h, cover);
    assert!(
        h.query_by_label("Application ID").is_none(),
        "nothing to type"
    );
    // The tests never reach the Discord of this computer.
    h.get_by_label("Procurando o Discord…");
    shot(&mut h, "61-settings-discord");
    go_to(&mut h, "Saída de áudio");
    shot(&mut h, "61-settings-output");
    go_to(&mut h, "Qualidade do som");
    shot(&mut h, "61-settings-sound");
    go_to(&mut h, "Sobre");
    shot(&mut h, "61-settings-about");
    go_to(&mut h, "Geral");
    h.get_by_label("Tema Papel").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Tema Papel");
    assert_eq!(crate::theme::theme().id, "paper");
    shot(&mut h, "61-settings-paper");
    click(&mut h, "Básico");
    settle(&mut h);
    assert!(
        h.query_by_label("Qualidade do som").is_none(),
        "only in advanced"
    );
    shot(&mut h, "61-settings-basic");
}

/// A short sound file with the tags given.
fn tagged(path: &std::path::Path, title: &str, artist: &str, album_artist: &str, number: u32) {
    use crate::decode::tests::{noise, write_wav};
    use lofty::config::WriteOptions;
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    write_wav(path, &noise(44_100 * 3, 16), 44_100, 2, 16);
    let mut tag = Tag::new(TagType::Id3v2);
    tag.set_title(title.into());
    tag.set_artist(artist.into());
    tag.insert_text(ItemKey::AlbumArtist, album_artist.into());
    let album = path.parent().unwrap().file_name().unwrap();
    tag.set_album(album.to_string_lossy().into_owned());
    tag.set_track(number);
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

/// Takes the files away for good: what a test made does not go to the real Recycle Bin.
struct NoBin;

impl crate::organize::Bin for NoBin {
    fn recycle(&self, files: &[PathBuf]) -> std::io::Result<()> {
        files.iter().try_for_each(std::fs::remove_file)
    }
}

#[test]
#[ignore = "needs a sound device"]
fn playlists_make_themselves_and_repeated_songs_leave_a_link() {
    let music = temp("twins-music");
    let _ = std::fs::remove_dir_all(&music);
    let (a, b) = (music.join("Céu/a.wav"), music.join("Céu/b.wav"));
    tagged(&a, "Sol", "Ana", "Ana", 1);
    tagged(&b, "Sol", "Ana", "Ana", 1);
    tagged(&music.join("Céu/c.wav"), "Lua", "Ana", "Ana", 2);
    tagged(&music.join("Coletânea/d.wav"), "Lua", "Ana", "Vários", 2);
    let mut h = open_at("twins", music, false);
    click(&mut h, "Automáticas");
    shot(&mut h, "90-smart");
    click(&mut h, "Nunca ouvidas");
    shot(&mut h, "91-never");
    open_settings(&mut h);
    h.get_by_label("Procurar repetidas").scroll_to_me();
    settle(&mut h);
    click(&mut h, "Procurar repetidas");
    shot(&mut h, "92-twins");
    let files = h.state().lib.files();
    let groups = crate::twins::find(&files);
    let going = crate::twins::going(&groups, None);
    assert_eq!(going.files.len(), 1);
    let gone = crate::source::TrackId::local(&going.files[0]);
    let state = h.state_mut();
    state.settings.favorites.push(gone.clone());
    h.get_by_label_contains("para a Lixeira (").click();
    settle(&mut h);
    shot(&mut h, "93-ask");
    click(&mut h, "Cancelar");
    let ctx = h.ctx.clone();
    (h.state_mut()).recycle_twins(&ctx, going, std::sync::Arc::new(NoBin));
    wait(&mut h, "the bin", |a| {
        a.lib.files().len() == 3 && !a.scanning()
    });
    let favorites = &h.state().settings.favorites;
    assert!(!favorites.contains(&gone) && favorites.len() == 1);
    assert!(a.exists() != b.exists());
}

/// Each name in a line of artists is a person of their own, with a page that has their guest tracks.
#[test]
#[ignore = "needs a sound device"]
fn each_name_on_a_track_leads_to_its_own_page() {
    let music = temp("guests-music");
    let _ = std::fs::remove_dir_all(&music);
    let line = "Plumasdecera, Big Rush, iknowfelipe, Blamecrxz";
    tagged(
        &music.join("Plumasdecera/Céu/1.wav"),
        "Maré",
        line,
        "Plumasdecera",
        1,
    );
    tagged(
        &music.join("Plumasdecera/Céu/2.wav"),
        "Sol",
        "Plumasdecera",
        "Plumasdecera",
        2,
    );
    let ryu = "Ryu, the Runner";
    let place = music.join(format!("{ryu}/Adulto/1.wav"));
    tagged(&place, "Swag", &format!("{ryu}, Big Rush"), ryu, 1);
    let mut h = open_at("guests", music, false);
    let names: Vec<String> = (h.state().lib.artists.iter())
        .map(|a| a.name.clone())
        .collect();
    let expected = ["Big Rush", "Blamecrxz", "iknowfelipe", "Plumasdecera", ryu];
    assert_eq!(names, expected);

    click(&mut h, "Faixas");
    shot(&mut h, "80-guest-tracks");
    // The second name of the first row.
    h.get_all_by_label("Ir para o artista Big Rush")
        .next()
        .unwrap()
        .click();
    settle(&mut h);
    assert_eq!(h.state().view, crate::app::View::Artist("Big Rush".into()));
    let lib = h.state().lib.clone();
    for title in ["Maré", "Swag"] {
        let t = lib.tracks.iter().find(|t| t.title == title).unwrap();
        assert!(h.query_by_label(&row_name(t)).is_some(), "{title}");
    }
    shot(&mut h, "81-guest-artist");
    // The player bar has a link for each one too.
    let first = lib.tracks.iter().find(|t| t.title == "Maré").unwrap();
    h.state().player.play(vec![first.clone()], 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    settle(&mut h);
    click(&mut h, "iknowfelipe, abrir o artista");
    assert_eq!(
        h.state().view,
        crate::app::View::Artist("iknowfelipe".into())
    );
    shot(&mut h, "82-guest-player");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    h.set_size([820.0, 640.0].into());
    click(&mut h, "Faixas");
    shot(&mut h, "83-guest-tracks-paper-820");
    click(&mut h, "Artistas");
    click(&mut h, "Big Rush");
    shot(&mut h, "84-guest-artist-paper-820");
    crate::theme::choose("");
}

/// The pages in the original theme, a black one and a light one, large and small.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_pages_in_three_themes() {
    let mut h = open("page-themes", false);
    let lib = h.state().lib.clone();
    h.state().player.play(lib.albums[0].tracks.clone(), 1);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    let ids = lib.tracks[..5].iter().map(|t| t.id.clone()).collect();
    h.state_mut()
        .settings
        .playlists
        .push(crate::store::Playlist {
            name: "Viagem".into(),
            tracks: ids,
            ..Default::default()
        });
    settle(&mut h);
    let first = format!("Abrir {}", lib.albums[0].title);
    for id in ["sixhz", "oled", "paper"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        for (width, height) in [(1240.0, 800.0), (820.0, 640.0)] {
            h.set_size([width, height].into());
            let name = |page: &str| format!("60-{id}-{width}-{page}");
            for page in [
                "Início",
                "Álbuns",
                "Artistas",
                "Faixas",
                "Favoritas",
                "Viagem",
            ] {
                click(&mut h, page);
                shot(&mut h, &name(page));
            }
            click(&mut h, "Álbuns");
            click(&mut h, &first);
            shot(&mut h, &name("album"));
            click(&mut h, "Artistas");
            click(&mut h, &lib.albums[0].artist);
            shot(&mut h, &name("artist"));
            h.state_mut().search = "a".into();
            shot(&mut h, &name("search"));
            h.state_mut().search.clear();
            click(&mut h, "Ajustes");
            shot(&mut h, &name("settings"));
            h.get_by_label("Licenças").scroll_to_me();
            shot(&mut h, &name("settings-end"));
        }
    }
    crate::theme::choose("");
}

fn shown(h: &Harness<'static, App>, text: &str) -> bool {
    h.query_all_by_label(text).next().is_some() || h.query_all_by_value(text).next().is_some()
}

/// The album's DR beside its quality, and the details of one of its files from the menu.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_dynamic_range_and_the_details_of_a_file() {
    let mut h = open("details", false);
    let lib = h.state().lib.clone();
    let album = &lib.albums[0];
    for t in &album.tracks {
        h.state().dynamics.hurry(&t.id);
    }
    let start = Instant::now();
    while h.state().dynamics.album(album).is_none() {
        assert!(start.elapsed() < Duration::from_secs(180), "not measured");
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    let dr = h.state().dynamics.album(album).unwrap();
    act(&mut h, Action::Go(View::Album(album.tracks[0].id.clone())));
    h.get_all_by_label(&format!("DR {dr}"))
        .next()
        .unwrap()
        .hover();
    settle(&mut h);
    settle(&mut h);
    assert!(shown(&h, crate::dr::EXPLAINED), "no tooltip");
    shot(&mut h, "90-album-dr");

    // The first is the page's own menu.
    h.get_all_by_label("Mais opções").nth(1).unwrap().click();
    settle(&mut h);
    click(&mut h, "Detalhes do arquivo");
    let read =
        |a: &App| (a.details.as_ref()).is_some_and(|d| d.rows().iter().any(|r| r.0 == "Canais"));
    wait(&mut h, "the file to be read", read);
    settle(&mut h);
    let track = &album.tracks[0];
    for text in [
        "Detalhes do arquivo",
        "Formato",
        "Canais",
        "Tamanho",
        "Faixa dinâmica",
    ] {
        assert!(shown(&h, text), "{text} is missing");
    }
    assert!(shown(&h, &h.state().dynamics.describe(track)));
    assert!(shown(&h, &track.id.path().unwrap().display().to_string()));
    h.get_by_label("Abrir pasta");
    shot(&mut h, "91-details");
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "92-details-820");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "93-details-paper-820");
    click(&mut h, "Fechar");
    assert!(h.state().details.is_none());
    shot(&mut h, "94-album-dr-paper-820");
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "95-album-dr-820");
}

/// Prints how long the app takes to build a frame of each page, with a real library:
/// `SIXHZ_DEMO=<music folder> cargo test --release frame_times -- --ignored --nocapture`
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn frame_times() {
    let mut h = open("frames", false);
    let all = h.state().lib.tracks.clone();
    println!("{} tracks", all.len());
    h.state().player.enqueue(all);
    for page in ["Início", "Álbuns", "Artistas", "Faixas", "Retrospectiva"] {
        click(&mut h, page);
        frame_time(&mut h, page);
    }
    h.state_mut().search = "a".into();
    settle(&mut h);
    frame_time(&mut h, "search");
    h.state_mut().search.clear();
    settle(&mut h);
    click(&mut h, "Fila");
    frame_time(&mut h, "with the queue");
}

fn frame_time(h: &mut Harness<'static, App>, what: &str) {
    let mut times: Vec<Duration> = (0..120)
        .map(|_| {
            let start = Instant::now();
            h.step();
            start.elapsed()
        })
        .collect();
    times.sort();
    println!("{what}: {:?} (slowest {:?})", times[60], times[119]);
}
/// The end of one track must run into the next by itself.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_next_track_follows() {
    let mut h = open("follow", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    let end = tracks[0].seconds - 1.0;
    h.state().player.play(tracks, 0);
    let first = h.state().player.current().unwrap().uid;
    h.state().player.seek(end);
    wait(&mut h, "the next track", |a| {
        a.player.current().unwrap().uid != first
    });
    wait(&mut h, "its sound", |a| a.player.position() > 0.3);
    assert!(h.state().player.is_playing());
}

/// A speaker on the network takes the music, says so in the bar, and gives it back.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_music_goes_to_a_speaker_and_comes_back() {
    use crate::cast::tests::FakeSpeaker;
    let mut h = open("cast", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    h.state().player.play(tracks, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    let speaker = FakeSpeaker::start();
    let cast = speaker.cast(crate::cast_media::tests::server());
    h.state_mut().player.cast_to(cast);
    speaker.expect("media LOAD");
    wait(&mut h, "the speaker", |a| a.player.is_playing());
    click(&mut h, "Ajustes");
    h.get_by_label("Caixa de teste (Chromecast, Teste)")
        .scroll_to_me();
    shot(&mut h, "cast-1-settings");
    click(&mut h, "Tocando na caixa Caixa de teste");
    shot(&mut h, "cast-2-badge");
    click(&mut h, "Voltar a tocar no PC");
    speaker.expect("receiver STOP");
    assert!(h.state().player.casting().is_none());
    wait(&mut h, "the PC", |a| a.player.path().is_some());
}

/// What is dropped on the window plays, in the library or not.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn dropped_music_plays() {
    use eframe::egui;
    #[derive(Debug)]
    struct Dropped(PathBuf);
    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            Err("the app reads the file itself".into())
        }
    }
    let give = |h: &mut Harness<'static, App>, path: PathBuf| {
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(path)));
        h.step();
    };
    let mut h = open("drop", false);
    let known = h.state().lib.tracks[3].clone();
    let path = known.id.path().unwrap().to_path_buf();

    h.input_mut().hovered_files = vec![egui::HoveredFile::default()];
    settle(&mut h);
    h.get_by_label("Solte para tocar");
    shot(&mut h, "32-drop");
    h.set_size([820.0, 640.0].into());
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "33-drop-small-paper");
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
    h.input_mut().hovered_files.clear();
    settle(&mut h);
    assert!(h.query_by_label("Solte para tocar").is_none());

    // A queue changed a moment before is not brought back into what is dropped.
    let album = h.state().lib.albums[3].tracks.clone();
    h.state_mut().play(album, 0);
    click(&mut h, "Fila");
    h.get_all_by_label("Remover da fila")
        .next()
        .unwrap()
        .click();
    settle(&mut h);
    assert!(h.query_by_label("Desfazer").is_some());
    give(&mut h, path.clone());
    wait(&mut h, "the dropped file", |a| {
        a.player.entries().len() == 1 && a.player.position() > 0.3
    });
    assert!(h.query_by_label("Desfazer").is_none());
    click(&mut h, "Fechar a fila");
    let queue = h.state().player.entries();
    assert_eq!(queue.len(), 1);
    assert!(std::sync::Arc::ptr_eq(&queue[0].track, &known));

    // A folder that the library does not have, with a name that is not plain ASCII.
    let folder = temp("solta").join("Canção é 音楽");
    std::fs::create_dir_all(&folder).unwrap();
    let copy = folder.join(path.file_name().unwrap());
    std::fs::copy(&path, &copy).unwrap();
    give(&mut h, folder.clone());
    wait(&mut h, "the dropped folder", |a| {
        let current = a.player.current().unwrap();
        current.track.id.path() == Some(&copy) && a.player.position() > 0.3
    });
    let state = h.state();
    let current = state.player.current().unwrap().track;
    assert_eq!((&current.title, current.rate), (&known.title, known.rate));
    assert!(state.lib.track(&current.id).is_none());
    assert_eq!(state.settings.folders.len(), 1);

    // Nothing to play: it says so, and the music goes on.
    std::fs::write(folder.join("capa.txt"), b"").unwrap();
    give(&mut h, folder.join("capa.txt"));
    settle(&mut h);
    h.get_by_label("Não há música para tocar no que você abriu");
    shot(&mut h, "34-drop-nothing");
    assert_eq!(h.state().player.current().unwrap().track.id, current.id);
    h.state().player.pause();
}
/// Reports what each output device does with exclusive mode. Takes over each one for a moment.
#[test]
#[ignore = "takes over the sound of the PC: only with SIXHZ_TAKE_OVER"]
fn exclusive_mode_on_every_device() {
    // Running every ignored test is not a yes to cutting what someone is listening to.
    if std::env::var_os("SIXHZ_TAKE_OVER").is_none() {
        return;
    }
    let mut h = open("exclusive", true);
    let devices = h.state().devices.clone();
    for device in devices {
        for rate in [44_100, 96_000, 192_000] {
            let lib = h.state().lib.clone();
            let Some(t) = lib
                .tracks
                .iter()
                .find(|t| t.rate == rate && t.bits.is_some())
            else {
                continue;
            };
            h.state().player.pause();
            std::thread::sleep(Duration::from_millis(80));
            h.state().player.set_output(Some(device.id.clone()), true);
            h.state().player.play(vec![t.clone()], 0);
            let start = Instant::now();
            while h.state().player.position() < 0.3 && start.elapsed() < Duration::from_secs(4) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let moved = h.state().player.position() >= 0.3;
            let state = match h.state().player.path() {
                Some(p) if p.exclusive => format!("exclusive, {} bits", p.out_bits),
                Some(p) => format!("shared: {}", p.fallback.unwrap_or_default()),
                None => "no stream".into(),
            };
            let error = h.state().player.take_error().unwrap_or_default();
            println!(
                "{} | {} | played={moved} | {state} {error}",
                device.name,
                t.quality()
            );
        }
    }
    h.state().player.pause();
    h.step();
}

// The frame of the app: search and history, zoom, playlists, undo, the queue, keys and sliders.

use crate::app::{Action, View};
use eframe::egui::{Event, PointerButton, Pos2, vec2};

fn press(h: &mut Harness<'static, App>, button: PointerButton) {
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos: Pos2::new(600.0, 300.0),
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
    settle(h);
}

fn type_in_search(h: &mut Harness<'static, App>, text: &str) {
    h.ctx
        .memory_mut(|m| m.request_focus(eframe::egui::Id::unique("search")));
    h.step();
    h.event(Event::Text(text.into()));
    settle(h);
}

fn act(h: &mut Harness<'static, App>, action: Action) {
    h.state_mut().actions.push(action);
    settle(h);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn escape_clears_the_search_and_back_brings_it_back() {
    let mut h = open("history", false);
    type_in_search(&mut h, "nara");
    shot(&mut h, "40-search-clear-button");
    h.key_press(Key::Escape);
    settle(&mut h);
    assert_eq!(h.state().search, "");

    type_in_search(&mut h, "nara");
    click(&mut h, "Limpar busca");
    assert_eq!(h.state().search, "");
    let field = eframe::egui::Id::unique("search");
    assert!(
        h.ctx.memory(|m| m.has_focus(field)),
        "the field lost the cursor"
    );
    // Nothing fires while typing.
    h.state().player.pause();
    h.key_press(Key::Space);
    h.key_press(Key::F1);
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    settle(&mut h);
    assert!(!h.state().player.is_playing());
    assert_eq!(h.state().player.volume(), 0.0);
    assert!(h.query_by_label("Ver os atalhos").is_none());

    // From a result to its album, and back to the results.
    h.event(Event::Text("nara".into()));
    settle(&mut h);
    let lib = h.state().lib.clone();
    let album = lib
        .albums
        .iter()
        .find(|a| a.artist == "Nara Seixal")
        .unwrap();
    click(&mut h, &format!("Abrir {}", album.title));
    assert!(matches!(h.state().view, View::Album(_)));
    press(&mut h, PointerButton::Extra1);
    assert_eq!((&h.state().view, &*h.state().search), (&View::Home, "nara"));
    act(&mut h, Action::Go(View::Albums));
    assert_eq!((&h.state().view, &*h.state().search), (&View::Albums, ""));
    h.key_press_modifiers(Modifiers::ALT, Key::ArrowLeft);
    settle(&mut h);
    assert_eq!((&h.state().view, &*h.state().search), (&View::Home, "nara"));
    // The search goes first.
    h.key_press(Key::BrowserBack);
    settle(&mut h);
    assert_eq!((&h.state().view, &*h.state().search), (&View::Home, ""));
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_size_of_the_interface_is_remembered() {
    let mut h = open("zoom", false);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Plus);
    settle(&mut h);
    assert_eq!((h.state().settings.zoom, h.ctx.zoom_factor()), (1.1, 1.1));
    act(&mut h, Action::SetZoom(1.5));
    assert_eq!(h.ctx.zoom_factor(), 1.5);
    let tracks = h.state().lib.albums[1].tracks.clone();
    h.state().player.play(tracks, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    shot(&mut h, "41-zoom-150");
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "42-zoom-150-small");
    h.key_press_modifiers(Modifiers::COMMAND, Key::Num0);
    settle(&mut h);
    assert_eq!(h.ctx.zoom_factor(), 1.0);
    // Far too big is only too big.
    act(&mut h, Action::SetZoom(9.0));
    assert_eq!(h.state().settings.zoom, 2.0);
    act(&mut h, Action::SetZoom(1.3));
    eframe::App::on_exit(h.state_mut(), None);
    drop(h);
    let h = launch(Store::at(temp("zoom")));
    assert_eq!((h.state().settings.zoom, h.ctx.zoom_factor()), (1.3, 1.3));
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn a_playlist_is_renamed_played_and_reordered_from_the_sidebar() {
    let mut h = open("rename", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    let ids: Vec<_> = tracks.iter().map(|t| t.id.clone()).collect();
    h.state_mut()
        .settings
        .playlists
        .push(crate::store::Playlist {
            name: "Viagem".into(),
            tracks: ids.clone(),
            ..Default::default()
        });
    settle(&mut h);
    h.get_by_label("Viagem").click_secondary();
    settle(&mut h);
    shot(&mut h, "43-playlist-menu");
    click(&mut h, "Renomear");
    shot(&mut h, "44-rename");
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("Estrada".into()));
    settle(&mut h);
    click(&mut h, "Salvar");
    assert_eq!(h.state().settings.playlists[0].name, "Estrada");

    h.get_by_label("Estrada").click_secondary();
    settle(&mut h);
    // The menu is the last of the "Tocar" buttons on screen.
    h.get_all_by_label("Tocar").last().unwrap().click();
    settle(&mut h);
    wait(&mut h, "playback", |a| a.player.current().is_some());
    h.state().player.pause();
    assert_eq!(h.state().player.current().unwrap().track.id, ids[0]);

    act(&mut h, Action::MoveInPlaylist(0, 0, 2));
    let moved = &h.state().settings.playlists[0].tracks;
    assert_eq!(moved[..3], [ids[1].clone(), ids[2].clone(), ids[0].clone()]);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn changes_can_be_undone_without_stopping_the_music() {
    let mut h = open("undo", false);
    let tracks = h.state().lib.albums[3].tracks.clone();
    h.state().player.play(tracks.clone(), 1);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    let playing = h.state().player.current().unwrap().uid;
    let order = |h: &Harness<'static, App>| {
        let entries = h.state().player.entries();
        entries.iter().map(|e| e.uid).collect::<Vec<_>>()
    };
    let before = order(&h);
    click(&mut h, "Fila");
    click(&mut h, "Esvaziar a fila");
    assert_eq!(h.state().player.entries().len(), 1);
    shot(&mut h, "45-undo-toast");
    let at = h.state().player.position();
    click(&mut h, "Desfazer");
    assert_eq!(order(&h), before);
    assert_eq!(h.state().player.current().unwrap().uid, playing);
    wait(&mut h, "more playback", |a| a.player.position() > at + 0.3);

    h.get_all_by_label("Remover da fila")
        .next()
        .unwrap()
        .click();
    settle(&mut h);
    assert_eq!(h.state().player.entries().len(), before.len() - 1);
    click(&mut h, "Desfazer");
    assert_eq!(order(&h), before);
    h.state().player.pause();

    let ids: Vec<_> = tracks.iter().map(|t| t.id.clone()).collect();
    h.state_mut()
        .settings
        .playlists
        .push(crate::store::Playlist {
            name: "Viagem".into(),
            tracks: ids.clone(),
            ..Default::default()
        });
    act(&mut h, Action::Go(View::Playlist(0)));
    act(&mut h, Action::RemoveFromPlaylist(0, 1));
    assert!(h.query_by_label("Removida de “Viagem”").is_some());
    click(&mut h, "Desfazer");
    assert_eq!(h.state().settings.playlists[0].tracks, ids);

    act(&mut h, Action::AskDeletePlaylist(0));
    click(&mut h, "Excluir");
    assert!(h.state().settings.playlists.is_empty());
    assert_eq!(h.state().view, View::Home);
    shot(&mut h, "46-undo-playlist");
    click(&mut h, "Desfazer");
    assert_eq!(h.state().settings.playlists[0].tracks, ids);
    assert_eq!(h.state().view, View::Playlist(0));

    // A folder keeps its music in the library while it can be undone.
    let count = h.state().lib.tracks.len();
    act(&mut h, Action::RemoveFolder(0));
    assert!(h.state().settings.folders.is_empty());
    click(&mut h, "Desfazer");
    assert_eq!(h.state().settings.folders.len(), 1);
    assert_eq!(h.state().lib.tracks.len(), count);
    act(&mut h, Action::RemoveFolder(0));
    wait(&mut h, "the music to go", |a| a.lib.tracks.is_empty());
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_queue_opens_at_the_track_playing_and_can_be_reordered() {
    let mut h = open("queue-panel", false);
    let all = h.state().lib.tracks.clone();
    // Thousands of entries, and only one of the first track: the one playing.
    let mut many: Vec<_> = all[1..].iter().cycle().take(3000).cloned().collect();
    many.insert(2000, all[0].clone());
    h.state().player.play(many, 2000);
    wait(&mut h, "playback", |a| a.player.position() > 0.2);
    h.state().player.pause();
    h.state().player.continue_with(all[1..4].to_vec());
    click(&mut h, "Fila");
    let current = h.get_by_label(&format!("Tocar {}", all[0].title)).rect();
    assert!(
        current.top() > 60.0 && current.bottom() < 700.0,
        "{current:?}"
    );
    shot(&mut h, "47-queue-at-current");
    let start = Instant::now();
    for _ in 0..30 {
        h.step();
    }
    println!("a frame with 3000 in the queue: {:?}", start.elapsed() / 30);

    let eight = all[..8].to_vec();
    h.state().player.play(eight, 0);
    h.state().player.pause();
    settle(&mut h);
    let row = |h: &Harness<'static, App>, i: usize| {
        h.get_by_label(&format!("Tocar {}", all[i].title)).rect()
    };
    let (from, to) = (row(&h, 5).center(), row(&h, 2).left_top() + vec2(30.0, 6.0));
    h.drag_at(from);
    h.step();
    for k in 1..=10 {
        h.hover_at(from + (to - from) * k as f32 / 10.0);
        h.step();
    }
    shot(&mut h, "48-queue-drag");
    h.drop_at(to);
    settle(&mut h);
    let titles = |h: &Harness<'static, App>| {
        let entries = h.state().player.entries();
        entries
            .iter()
            .map(|e| e.track.id.clone())
            .collect::<Vec<_>>()
    };
    let wanted = [0, 1, 5, 2, 3, 4, 6, 7].map(|i| all[i].id.clone());
    assert_eq!(titles(&h), wanted);

    h.get_by_label(&format!("Tocar {}", all[1].title))
        .click_secondary();
    settle(&mut h);
    shot(&mut h, "49-queue-menu");
    click(&mut h, "Mover para baixo");
    let wanted = [0, 5, 1, 2, 3, 4, 6, 7].map(|i| all[i].id.clone());
    assert_eq!(titles(&h), wanted);

    act(&mut h, Action::SetTheme("paper"));
    shot(&mut h, "50-queue-paper");
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "51-queue-small");
    crate::theme::choose("");
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn keys_and_sliders_move_the_music_and_the_volume() {
    let mut h = open("keys", false);
    let tracks = h.state().lib.albums[4].tracks.clone();
    h.state().player.play(tracks, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    // Paused from here on, so that a louder volume stays silent.
    h.state().player.pause();
    h.state().player.seek(3.0);
    settle(&mut h);
    let near = |h: &Harness<'static, App>, at: f64| (h.state().player.position() - at).abs() < 0.3;
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowRight);
    settle(&mut h);
    let seconds = h.state().player.current().unwrap().track.seconds;
    assert!(
        near(&h, 13.0),
        "{} of {seconds}",
        h.state().player.position()
    );
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowLeft);
    settle(&mut h);
    assert!(near(&h, 3.0));
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    settle(&mut h);
    assert_eq!(h.state().player.volume(), 0.05);
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowDown);
    h.key_press_modifiers(Modifiers::COMMAND, Key::M);
    settle(&mut h);
    assert!(h.state().player.volume() >= 0.5);
    h.key_press_modifiers(Modifiers::COMMAND, Key::M);
    settle(&mut h);
    assert_eq!(h.state().player.volume(), 0.0);
    h.key_press(Key::F1);
    settle(&mut h);
    assert!(h.query_by_label("Ver os atalhos").is_some());
    shot(&mut h, "52-shortcuts");
    h.key_press(Key::Escape);
    settle(&mut h);

    // Focused sliders take the arrows.
    h.get_by_label("Posição na faixa").focus();
    settle(&mut h);
    h.key_press(Key::ArrowRight);
    settle(&mut h);
    assert!(near(&h, 8.0), "{}", h.state().player.position());
    h.get_by_label("Volume").focus();
    settle(&mut h);
    h.key_press(Key::ArrowUp);
    settle(&mut h);
    assert_eq!(h.state().player.volume(), 0.05);
    h.key_press(Key::ArrowDown);
    settle(&mut h);
    assert_eq!(h.state().player.volume(), 0.0);
    shot(&mut h, "53-volume-focus");

    // The wheel over the volume.
    let volume = h.get_by_label("Volume").rect();
    h.hover_at(volume.center());
    h.step();
    let wheel = |h: &mut Harness<'static, App>, notches: f32| {
        h.event(Event::MouseWheel {
            unit: eframe::egui::MouseWheelUnit::Line,
            delta: vec2(0.0, notches),
            modifiers: Modifiers::NONE,
            phase: eframe::egui::TouchPhase::Move,
            source: eframe::egui::MouseWheelSource::Unknown,
        });
        settle(h);
    };
    wheel(&mut h, 2.0);
    assert!((h.state().player.volume() - 0.1).abs() < 1e-4);
    shot(&mut h, "54-volume-note");
    wheel(&mut h, -3.0);
    assert_eq!(h.state().player.volume(), 0.0);
    assert!(h.query_by_label("0%").is_some());

    // Where a click on the bar would go.
    let bar = h.get_by_label("Posição na faixa").rect();
    let at = bar.left_center() + vec2(bar.width() * 0.3, 0.0);
    h.hover_at(at);
    settle(&mut h);
    let total = h.state().player.current().unwrap().track.seconds;
    let value = crate::widgets::slider_value(bar, at.x) as f64;
    assert!(
        h.query_by_label(&crate::widgets::clock(value * total))
            .is_some()
    );
    shot(&mut h, "55-time-preview");

    // The title and the artist lead to their pages.
    let entry = h.state().player.current().unwrap();
    click(&mut h, &format!("{}, abrir o álbum", entry.track.title));
    assert!(matches!(h.state().view, View::Album(_)));
    click(&mut h, &format!("{}, abrir o artista", entry.track.artist));
    assert_eq!(
        h.state().view,
        View::Artist(entry.track.album_artist.clone())
    );

    click(&mut h, "Equalizador");
    h.get_by_label("Faixa de 1k Hz").focus();
    settle(&mut h);
    h.key_press(Key::ArrowUp);
    h.key_press(Key::ArrowUp);
    settle(&mut h);
    assert_eq!(h.state().settings.equalizer.bands[5], 1.0);
    shot(&mut h, "56-eq-focus");
    h.get_all_by_label("Balanço").last().unwrap().focus();
    settle(&mut h);
    h.key_press(Key::ArrowLeft);
    settle(&mut h);
    assert_eq!(h.state().settings.equalizer.balance, -0.05);
}

/// The level meter in the quality details: silence at volume zero, then what it is fed.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_level_meter_shows_what_goes_out() {
    let mut h = open("meter", false);
    let title = h.state().lib.albums[0].title.clone();
    click(&mut h, &format!("Abrir {title}"));
    click(&mut h, "Aleatório");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    click(&mut h, "Detalhes da qualidade");
    h.get_by_label("Nível na saída: sem som");
    assert!(h.query_by_label_contains("Clipou").is_none());

    h.state().player.pause();
    wait(&mut h, "the pause", |a| !a.player.is_playing());
    // The device lets the last sound out before the meters fall silent.
    std::thread::sleep(Duration::from_millis(1500));
    let uid = h.state().player.current().unwrap().uid;
    let readout = h.state().player.readout();
    readout.store(crate::meter::Reading {
        peak: [0.5, 1.0],
        rms: [0.2, 0.6],
        clipped: [false, true],
    });
    readout.count(uid, 3);
    act(&mut h, Action::SetMeter(true));
    if h.query_by_label("Fonte").is_none() {
        click(&mut h, "Detalhes da qualidade");
    }
    h.get_by_label("Clipou 3 vezes nesta faixa.");
    // In the details and beside the volume.
    assert_eq!(h.get_all_by_label("Nível na saída: pico 0 dB").count(), 2);
    shot(&mut h, "60-meter");
    h.set_size([820.0, 640.0].into());
    for id in ["sixhz", "paper"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        settle(&mut h);
        if h.query_by_label("Fonte").is_none() {
            click(&mut h, "Detalhes da qualidade");
        }
        shot(&mut h, &format!("61-meter-{id}-820"));
    }
    crate::theme::choose("");
}

/// What the app itself, not egui, asked to be drawn again over a second: where, and the soonest.
fn own_repaints(h: &mut Harness<'static, App>) -> (Vec<String>, Duration) {
    let soonest = std::sync::Arc::new(std::sync::Mutex::new(Duration::MAX));
    let seen = soonest.clone();
    h.ctx.set_repaint_observer(move |info| {
        let mut soonest = seen.lock().unwrap();
        *soonest = (*soonest).min(info.delay);
    });
    let mut causes = Vec::new();
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(20));
        h.step();
        let own = h.ctx.repaint_causes().into_iter();
        // Code of this crate is named from its folder; egui's from the full path.
        let own = own.filter(|c| !std::path::Path::new(c.file).is_absolute());
        causes.extend(own.map(|c| c.to_string()));
    }
    h.ctx.set_repaint_observer(|_| {});
    let soonest = *soonest.lock().unwrap();
    (causes, soonest)
}

/// Playing, only the clock moves: a few frames a second. Paused, nothing is drawn at all.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn nothing_is_drawn_that_does_not_change() {
    let mut h = open("repaints", false);
    // The measures of new music are shown as they come.
    let done = |a: &App| a.sounds.missing() + a.dynamics.missing() == 0;
    wait_up_to(&mut h, Duration::from_secs(90), "the measures", done);
    act(&mut h, Action::SetMeter(true));
    let title = h.state().lib.albums[0].title.clone();
    click(&mut h, &format!("Abrir {title}"));
    click(&mut h, "Aleatório");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    // Settings that changed are saved first.
    wait_up_to(&mut h, Duration::from_secs(5), "the save", |a| {
        a.dirty.is_none()
    });
    let (_, soonest) = own_repaints(&mut h);
    assert!(soonest >= Duration::from_millis(200), "{soonest:?}");
    click(&mut h, "Início");
    let (causes, soonest) = own_repaints(&mut h);
    assert!(
        soonest >= Duration::from_millis(200),
        "{soonest:?} {causes:?}"
    );

    h.state().player.pause();
    wait(&mut h, "the pause", |a| !a.player.is_playing());
    std::thread::sleep(Duration::from_millis(1500));
    wait_up_to(&mut h, Duration::from_secs(5), "the save", |a| {
        a.dirty.is_none()
    });
    settle(&mut h);
    let (causes, _) = own_repaints(&mut h);
    assert!(causes.is_empty(), "{causes:?}");
}

/// Words of a track in a temporary library, a .lrc beside the first, plain ones in the tags of the
/// second and none in the third.
fn lyrics_library(music: &std::path::Path) {
    use crate::decode::tests::write_wav;
    use lofty::config::WriteOptions;
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    let album = music.join("Elis/Canções");
    std::fs::create_dir_all(&album).unwrap();
    let make = |n: u32, title: &str, words: Option<&str>| {
        let path = album.join(format!("{n}.wav"));
        write_wav(&path, &vec![0; 44_100 * 2 * 20], 44_100, 2, 16);
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title(title.into());
        tag.set_artist("Elis".into());
        tag.set_album("Canções".into());
        tag.set_track(n);
        if let Some(words) = words {
            tag.insert_text(ItemKey::UnsyncLyrics, words.into());
        }
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
        path
    };
    let first = make(1, "Sincronizada", None);
    let lrc: String = (0..10)
        .map(|i| format!("[00:{:02}.00]Linha número {}\n", i * 2, i + 1))
        .collect();
    std::fs::write(first.with_extension("lrc"), format!("[ar:Elis]\n{lrc}")).unwrap();
    make(2, "Sem sincronia", Some("Primeira linha\nSegunda linha"));
    make(3, "Sem letra", None);
}

fn play_paused_at(h: &mut Harness<'static, App>, i: usize, seconds: f64) {
    let tracks = h.state().lib.albums[0].tracks.clone();
    let title = tracks[i].title.clone();
    h.state().player.play(tracks, i);
    wait(h, "playback", |a| {
        a.player.current().is_some_and(|e| e.track.title == title) && a.player.position() > 0.2
    });
    h.state().player.pause();
    h.state().player.seek(seconds);
    wait(h, "the seek", |a| {
        (a.player.position() - seconds).abs() < 0.3
    });
    settle(h);
    wait(h, "the lyrics", |a| {
        a.view != crate::app::View::Lyrics || a.lyrics.found().is_some()
    });
    settle(h);
}

#[test]
#[ignore = "needs a sound device"]
fn the_lyrics_follow_the_music() {
    let music = temp("lyrics-music");
    let _ = std::fs::remove_dir_all(&music);
    lyrics_library(&music);
    let mut h = open_at("lyrics", music, false);
    play_paused_at(&mut h, 0, 7.0);
    click(&mut h, "Letra");
    assert_eq!(h.state().view, crate::app::View::Lyrics);
    wait(&mut h, "the lyrics", |a| a.lyrics.found().is_some());
    settle(&mut h);
    // 6 s is the time of the fourth line.
    assert_eq!(h.state().lyrics.line(), Some(3));
    shot(&mut h, "90-lyrics");
    click(&mut h, "Linha número 8");
    wait(&mut h, "the seek", |a| {
        (a.player.position() - 14.0).abs() < 0.3
    });
    settle(&mut h);
    assert_eq!(h.state().lyrics.line(), Some(7));
    shot(&mut h, "91-lyrics-after-click");
    h.set_size([820.0, 640.0].into());
    for id in ["sixhz", "paper", "oled"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        shot(&mut h, &format!("92-lyrics-{id}-820"));
    }
    play_paused_at(&mut h, 1, 1.0);
    assert!(shown(&h, "Letra sem sincronia"));
    shot(&mut h, "93-lyrics-plain-oled-820");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    play_paused_at(&mut h, 2, 1.0);
    // Not clicked: that would ask lrclib.net.
    assert!(h.query_by_label("Buscar letra na internet").is_some());
    shot(&mut h, "94-lyrics-none-paper-820");
    click(&mut h, "Letra");
    assert_ne!(h.state().view, crate::app::View::Lyrics);
    crate::theme::choose("");
}

/// Loose files in the music folder: the review of where they go, organizing them and undoing it.
#[test]
#[ignore = "needs a sound device"]
fn organizing_new_music_after_a_review() {
    use crate::organize::{Window, tests::*};
    use lofty::prelude::ItemKey;
    let music = library("ui-organize-music");
    let tags = |artist, album, title| {
        [
            (ItemKey::TrackArtist, artist),
            (ItemKey::AlbumTitle, album),
            (ItemKey::TrackTitle, title),
        ]
    };
    let more = [
        (
            "Tyler, The Creator/Flower Boy/Tyler, The Creator - See You Again.wav",
            "Tyler, The Creator",
            "Flower Boy",
            "See You Again",
        ),
        ("05.wav", "Tyler, The Creator", "IGOR", "EARFQUAKE"),
        ("06.wav", "Tyler, The Creator", "IGOR", "A BOY IS A GUN*"),
        ("07.wav", "Caio, Bia", "Ao Vivo: Rio", "Abertura"),
    ];
    for (i, (file, artist, album, title)) in more.into_iter().enumerate() {
        song(&music.join(file), &tags(artist, album, title), 0.5, 10 + i);
    }
    let mut h = open_at("ui-organize", music.clone(), false);
    let bin = temp("ui-organize-bin");
    h.state_mut().organizer.bin = std::sync::Arc::new(FakeBin(bin.clone(), Default::default()));
    click(&mut h, "Ajustes");
    let ctx = h.ctx.clone();
    crate::organize::plan_now(h.state_mut(), &ctx, false);
    let review = |a: &App| matches!(a.organizer.window, Some(Window::Review(_)));
    wait(&mut h, "the review", review);
    shot(&mut h, "organize-review");
    assert!(shown(
        &h,
        "5 vão para pastas de artistas, 1 repetida vai para a Lixeira, 1 fica onde está"
    ));
    assert!(shown(&h, "Tyler, The Creator - A BOY IS A GUN_.wav"));
    h.set_size([820.0, 640.0].into());
    shot(&mut h, "organize-review-820");
    crate::theme::choose("paper");
    crate::widgets::install_theme(&h.ctx);
    shot(&mut h, "organize-review-paper-820");

    click(&mut h, "Organizar");
    let done = |a: &App| matches!(a.organizer.window, Some(Window::Done(..)));
    wait(&mut h, "the moves", done);
    assert!(music.join("Ana/Disco/Ana - Dois？.wav").is_file());
    assert!(bin.join("02 y.wav").is_file());
    shot(&mut h, "organize-done-paper-820");
    click(&mut h, "Desfazer");
    let undone = |a: &App| matches!(&a.organizer.window, Some(Window::Done(_, false)));
    wait(&mut h, "the undo", undone);
    assert!(music.join("01 x.wav").is_file() && music.join("05.wav").is_file());
    // The folders the run made are gone again.
    assert!(!music.join("Tyler, The Creator/IGOR").exists() && !music.join("Caio").exists());
    shot(&mut h, "organize-undone-paper-820");
    crate::theme::choose("");
    crate::widgets::install_theme(&h.ctx);
}

/// The moon in the player bar sets the timer, and says when the music stops.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_sleep_timer_from_the_player_bar() {
    let mut h = open("sleep", false);
    let albums = &h.state().lib.albums;
    let album = albums.iter().find(|a| a.tracks.len() > 1).unwrap();
    let album = album.tracks.clone();
    h.state().player.play(album, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    for id in ["sixhz", "paper"] {
        crate::theme::choose(id);
        crate::widgets::install_theme(&h.ctx);
        h.state_mut().sleep = Default::default();
        settle(&mut h);
        click(&mut h, "Timer para dormir");
        shot(&mut h, &format!("70-sleep-menu-{id}"));
        assert!(h.query_by_label("Em 15 min").is_some());
        assert!(h.query_by_label("No fim do álbum").is_some());
        assert!(h.query_by_label("Desligar timer").is_none());
        click(&mut h, "Em 15 min");
        assert!(h.state().sleep.remaining(Instant::now()) > Some(Duration::from_secs(14 * 60)));
        h.get_by_label("Para em 15 min").hover();
        shot(&mut h, &format!("70-sleep-on-{id}"));
        // Away from the tooltip, which has the same text.
        h.get_by_label("Fila").hover();
        settle(&mut h);
        click(&mut h, "Para em 15 min");
        click(&mut h, "Desligar timer");
        assert!(h.state().sleep.timer().is_none());
    }
    // A small window has the timer in the menu of the bar, which lights up while it runs.
    h.set_size([820.0, 640.0].into());
    settle(&mut h);
    assert!(h.query_by_label("Timer para dormir").is_none());
    click(&mut h, "Mais controles");
    click(&mut h, "No fim desta música");
    assert_eq!(h.state().sleep.timer(), Some(crate::sleep::Timer::Track));
    click(&mut h, "Mais controles");
    assert!(shown(&h, "Para no fim desta música"));
    shot(&mut h, "70-sleep-menu-paper-820");
    click(&mut h, "Desligar timer");
    assert!(h.state().sleep.timer().is_none());
    assert_eq!(h.state().settings.volume, 0.0);
    crate::theme::choose("");
}

/// The player bar at 1240, 1000 and 820 points: the quality stays whole and nothing overlaps.
/// What has no room goes in a menu.
#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_player_bar_folds_what_does_not_fit() {
    let mut h = open("bar", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    h.state().player.play(tracks, 0);
    wait(&mut h, "playback", |a| a.player.position() > 0.3);
    h.state().player.pause();
    act(&mut h, Action::SetMeter(true));
    let controls = [
        "Letra",
        "Repetir tudo",
        "Posição na faixa",
        "Volume",
        "Ligar o som",
        "Timer para dormir",
        "Fila",
        "Mini player",
        "Equalizador",
        "Mais controles",
        "Detalhes da qualidade",
    ];
    for (width, height, folded) in [(1240.0, 800.0, 0), (1000.0, 700.0, 3), (820.0, 640.0, 3)] {
        h.set_size([width, height].into());
        for id in ["sixhz", "paper"] {
            crate::theme::choose(id);
            crate::widgets::install_theme(&h.ctx);
            shot(&mut h, &format!("95-bar-{id}-{width}"));
            let rects: Vec<_> = controls
                .iter()
                .filter_map(|l| h.query_by_label(l).map(|n| (l, n.rect())))
                .collect();
            for (i, (a, ra)) in rects.iter().enumerate() {
                assert!(ra.right() <= width, "{a} is out at {width}");
                for (b, rb) in &rects[i + 1..] {
                    let both = ra.intersect(*rb);
                    let overlap = both.width() > 0.5 && both.height() > 0.5;
                    assert!(!overlap, "{a} and {b} overlap at {width}");
                }
            }
            let badge = h.get_by_label("Detalhes da qualidade").rect();
            assert!(badge.width() >= 110.0, "{width}: {badge:?}");
            let inline = ["Timer para dormir", "Equalizador", "Mini player"];
            let gone = inline.iter().filter(|l| h.query_by_label(l).is_none());
            assert_eq!(gone.count(), folded, "{width}");
            assert_eq!(h.query_by_label("Mais controles").is_some(), folded > 0);
        }
    }
    click(&mut h, "Mais controles");
    for label in ["Mini player", "Equalizador", "Em 15 min"] {
        assert!(h.query_by_label(label).is_some(), "{label}");
    }
    shot(&mut h, "95-bar-menu-paper-820");
    click(&mut h, "Equalizador");
    assert_eq!(h.state().view, View::Equalizer);
    crate::theme::choose("");
}

/// The app's mark beside the sidebar's colours, large and at its real size, in a dark, a light and a
/// black theme. Needs no sound device.
#[test]
#[ignore = "writes pictures to SIXHZ_SHOTS"]
fn the_mark_in_three_themes() {
    for id in ["sixhz", "paper", "oled"] {
        crate::theme::choose(id);
        let mut h = Harness::builder()
            .with_size(vec2(300.0, 120.0))
            .build_ui(|ui| {
                install_theme(ui.ctx());
                let rect = ui.max_rect();
                ui.painter()
                    .rect_filled(rect, 0.0, crate::theme::theme().side);
                crate::widgets::logo(ui.painter(), rect.center() - vec2(70.0, 0.0), 96.0);
                crate::widgets::logo(ui.painter(), rect.center() + vec2(70.0, 0.0), 28.0);
            });
        // Setting the theme asks for another frame each time, so the picture never settles.
        h.run_steps(3);
        if let Some(dir) = std::env::var_os("SIXHZ_SHOTS") {
            let path = PathBuf::from(dir).join(format!("90-mark-{id}.png"));
            h.render().unwrap().save(path).unwrap();
        }
    }
    crate::theme::choose("sixhz");
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_basic_mode_shows_the_essential_and_keeps_every_setting() {
    let mut h = open("mode", false);
    let state = h.state_mut();
    let mut equalizer = state.settings.equalizer.clone();
    (equalizer.on, equalizer.bands[0]) = (true, 4.0);
    state.set_equalizer(equalizer.clone());
    state.settings.leveling = Leveling::Track;
    state.settings.meter = true;
    open_settings(&mut h);
    click(&mut h, "Básico");
    shot(&mut h, "80-basic-settings");
    assert!(h.state().settings.basic);
    assert_eq!(h.state().sounds.missing(), 0, "still measuring");
    for gone in ["Mesma vibe", "Retrospectiva", "Streaming", "Modo exclusivo"] {
        assert!(h.query_by_label(gone).is_none(), "{gone}");
    }
    click(&mut h, "Álbuns");
    let title = h.state().lib.albums[0].title.clone();
    click(&mut h, &format!("Abrir {title}"));
    click(&mut h, "Aleatório");
    wait(&mut h, "playback", |a| a.player.position() > 0.5);
    assert!(h.query_by_label("Equalizador").is_none());
    assert!(h.query_by_label("Letra").is_none());
    shot(&mut h, "81-basic-playing");
    h.state().player.pause();
    click(&mut h, "Ajustes");
    click(&mut h, "Avançado");
    assert!(h.state().settings.equalizer == equalizer);
    assert!(h.state().settings.leveling == Leveling::Track && h.state().settings.meter);
    assert!(h.query_by_label("Mesma vibe").is_some());
    measured(&mut h);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn sharing_the_queue_a_card_and_lastfm() {
    let mut h = open("social", false);
    let ctx = h.ctx.clone();
    let tracks = h.state().lib.albums[0].tracks.clone();
    act(&mut h, Action::PlayInOrder(tracks.clone(), 0));
    h.state_mut().player.pause();
    act(&mut h, Action::Card(tracks[0].clone()));
    let start = Instant::now();
    while !shown(&h, "Salvar imagem") {
        assert!(start.elapsed() < Duration::from_secs(60), "no card");
        std::thread::sleep(Duration::from_millis(50));
        h.step();
    }
    shot(&mut h, "95-card");
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(!shown(&h, "Salvar imagem"));

    h.state_mut().start_lastfm(&ctx, None);
    h.state_mut().set_party(&ctx, true);
    open_settings(&mut h);
    h.get_by_label("Shared secret").scroll_to_me();
    shot(&mut h, "96-lastfm");
    h.get_by_label("Copiar o link").scroll_to_me();
    shot(&mut h, "97-party");
    act(&mut h, Action::Go(View::Home));
    click(&mut h, "Fila");
    click(&mut h, "Fila compartilhada");
    shot(&mut h, "98-party-queue");
    act(&mut h, Action::SetBasic(true));
    assert!(!shown(&h, "Fila compartilhada") && !shown(&h, "Last.fm"));
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn an_album_is_converted() {
    let mut h = open("convert", false);
    let to = temp("convert-page");
    let _ = std::fs::remove_dir_all(&to);
    h.state_mut().settings.convert_to = Some(to.clone());
    let tracks = h.state().lib.albums[0].tracks.clone();
    act(&mut h, Action::Convert(tracks.clone()));
    shot(&mut h, "110-convert");
    click(&mut h, "FLAC");
    click(&mut h, "De CD (16 bits)");
    shot(&mut h, "111-convert-flac");
    click(&mut h, "MP3");
    let songs = crate::widgets::count(tracks.len(), "música", "músicas");
    click(&mut h, &format!("Converter {songs}"));
    shot(&mut h, "112-convert-going");
    wait(&mut h, "the conversion", |a| a.converter.job.is_none());
    shot(&mut h, "113-convert-done");
    click(&mut h, "Fechar");
    // `<artist>\<album>\<track>`.
    let inside = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        let all = std::fs::read_dir(dir).unwrap();
        all.map(|e| e.unwrap().path()).collect()
    };
    let albums = inside(&to)
        .iter()
        .flat_map(|a| inside(a))
        .collect::<Vec<_>>();
    let files = albums.iter().flat_map(|a| inside(a)).collect::<Vec<_>>();
    assert_eq!(files.len(), tracks.len());
    assert!(files.iter().all(|f| f.extension().unwrap() == "mp3"));
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn an_asio_driver_is_chosen_and_begins_low() {
    let mut h = open("asio", false);
    let id = format!("{}{{a}}", crate::output::ASIO);
    let name = "ASIO: DAC de teste";
    let device = crate::output::DeviceInfo {
        id: id.clone(),
        name: name.into(),
    };
    h.state_mut().devices.push(device);
    h.state_mut().player.set_volume(1.0);
    act(&mut h, Action::Go(View::Settings));
    h.get_by_label(name).scroll_to_me();
    h.run_steps(5);
    shot(&mut h, "114-asio-list");
    // What was silenced on the speakers comes back low here.
    click(&mut h, "Silenciar");
    click(&mut h, name);
    let volume = |h: &Harness<'static, App>| (h.state().player.volume() * 100.0).round();
    assert_eq!(volume(&h), 0.0);
    click(&mut h, "Ligar o som");
    assert_eq!(volume(&h), 20.0);
    h.run_steps(5);
    shot(&mut h, "115-asio-chosen");
    // The basic mode has the outputs of Windows alone, at their own volume, and keeps the choice.
    act(&mut h, Action::SetBasic(true));
    assert_eq!(h.state().player.output(), (None, false));
    assert_eq!(volume(&h), 0.0);
    assert!(h.query_by_label(name).is_none());
    act(&mut h, Action::SetBasic(false));
    assert_eq!(h.state().player.output().0, Some(id));
    assert_eq!(volume(&h), 20.0);
}

#[test]
#[ignore = "needs a sound device and SIXHZ_DEMO"]
fn the_origin_and_the_spectrogram_of_a_file() {
    let mut h = open("spectrum", false);
    let tracks = h.state().lib.albums[0].tracks.clone();
    wait_up_to(&mut h, Duration::from_secs(180), "the origins", |a| {
        a.origins.missing() == 0
    });
    act(&mut h, Action::Details(tracks[0].clone()));
    assert!(shown(&h, &h.state().origins.describe(&tracks[0])));
    shot(&mut h, "99-details-origin");
    click(&mut h, "Espectrograma");
    wait(&mut h, "the spectrogram", |a| {
        a.spectrum.as_ref().is_some_and(|s| s.is_ready())
    });
    shot(&mut h, "100-spectrum");
    click(&mut h, "Fechar");
    open_settings(&mut h);
    h.get_by_label("Falso hi-res").scroll_to_me();
    shot(&mut h, "101-doubtful");
}
