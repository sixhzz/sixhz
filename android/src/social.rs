//! What the phone shows of the things to share: the account of Last.fm, the shared queue and the
//! card of a song. What they do is in `lastfm.rs`, `party.rs` and `card.rs`. The first two go on
//! without the screens, so they are kept here and not in the app.

use crate::app::{App, Sheet};
use crate::bridge;
use crate::icons::Icon;
use crate::lastfm::{self, Account, LastFm, Status, Ways};
use crate::library::Track;
use crate::listens::Listen;
use crate::listens::{Period, Recap};
use crate::pages::spinner;
use crate::party::Party;
use crate::player::Player;
use crate::qr::{self, Qr};
use crate::source::Sources;
use crate::source::TrackId;
use crate::touch::{self, choice, icon_button, note, pill};
use crate::widgets::*;
use eframe::egui::{self, RichText, Ui, vec2};
use image::RgbImage;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// In the folder that Android keeps from the other apps.
const ACCOUNT: &str = "lastfm-account.json";

static LASTFM: OnceLock<LastFm> = OnceLock::new();
static PARTY: Mutex<Option<Party>> = Mutex::new(None);

fn party() -> MutexGuard<'static, Option<Party>> {
    PARTY.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub struct Social {
    key: String,
    secret: String,
    /// The page that was opened for the listener to allow the app.
    opened: String,
    code: Option<(String, Qr)>,
    error: Option<String>,
    drawing: Option<Receiver<Option<Vec<u8>>>>,
}

fn keep(file: &Path, account: Option<&Account>) {
    let done = match account {
        Some(a) => crate::files::replace(file, &serde_json::to_vec(a).unwrap_or_default()),
        None => match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    if let Err(e) = done {
        crate::log::write(&format!("could not keep the account of Last.fm: {e}"));
    }
}

/// Opens the account of Last.fm, once. In the basic mode it waits without a word.
pub fn start(dir: &Path, on: bool) {
    let fm = LASTFM.get_or_init(|| {
        let file = dir.join(ACCOUNT);
        let account = (std::fs::read(&file).ok()).and_then(|t| serde_json::from_slice(&t).ok());
        let ways = Ways {
            post: Box::new(|form| crate::web::post(lastfm::API, form)),
            keep: Box::new(move |account| keep(&file, account)),
            news: Box::new(bridge::repaint),
        };
        LastFm::start(dir, account, on, ways)
    });
    fm.set_on(on);
}

/// What ended, told by the keeper.
pub fn heard(listens: &[Listen]) {
    if let Some(fm) = LASTFM.get() {
        fm.played(listens);
    }
}

/// Tells Last.fm and the guests of the queue what plays. Called often by the keeper.
pub fn follow(player: &Player) {
    let current = player.current();
    if let Some(fm) = LASTFM.get() {
        let track = current.as_ref().map(|e| (&*e.track, e.uid));
        fm.playing(track, player.is_playing());
    }
    if let Some(party) = &*party() {
        let entries = player.entries();
        let now = current.map(|e| e.uid);
        let at = entries.iter().position(|e| Some(e.uid) == now).unwrap_or(0);
        let coming = entries.iter().skip(at).map(|e| &*e.track);
        party.publish(coming);
    }
}

/// A key that nobody guesses.
fn new_key() -> Option<String> {
    #[cfg(target_os = "android")]
    let bytes = {
        use std::io::Read;
        let mut bytes = [0; 10];
        let mut random = std::fs::File::open("/dev/urandom").ok()?;
        random.read_exact(&mut bytes).ok()?;
        bytes
    };
    // Only the tests run anywhere else.
    #[cfg(not(target_os = "android"))]
    let bytes = [7u8; 10];
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn start_party(player: Arc<Player>, sources: Sources) -> Result<Party, String> {
    let key = new_key().ok_or("o celular não criou uma chave")?;
    let add = move |track, _: &str| player.enqueue(vec![track]);
    let cover = move |t: &Track| crate::card::small(&sources.cover(&t.id)?, 160);
    let address = if cfg!(target_os = "android") {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    Party::start(address, key, add, cover).map_err(|e| e.to_string())
}

impl App {
    pub fn tick_social(&mut self) {
        if self.settings.basic {
            return;
        }
        if let Some(Status::Allow(page)) = LASTFM.get().map(LastFm::status)
            && page != self.social.opened
        {
            bridge::open_url(&page);
            self.social.opened = page;
        }
        if let Some(party) = &*party() {
            match self.settings.pc {
                Some(_) => party.follow(&[&self.lib, &self.pc_lib]),
                None => party.follow(&[&self.lib]),
            }
        }
        if let Some(Ok(drawn)) = self.social.drawing.as_ref().map(Receiver::try_recv) {
            self.social.drawing = None;
            match drawn {
                Some(png) => bridge::share(&png),
                None => self.notify("Não foi possível criar o card"),
            }
        }
    }

    /// The basic mode has none of these.
    pub fn share_in_mode(&mut self, basic: bool) {
        if basic {
            *party() = None;
        }
        start(&self.data_dir(), !basic);
    }

    pub fn set_party(&mut self, on: bool) {
        self.social.error = None;
        // The old one frees its port before a new one asks for it.
        *party() = None;
        if !on {
            return;
        }
        match start_party(self.player.clone(), self.sources()) {
            Ok(new) => *party() = Some(new),
            Err(why) => self.social.error = Some(why),
        }
        self.tick_social();
        follow(&self.player);
    }

    /// Draws the card of `track`, and then asks Android where it goes.
    pub fn share_card(&mut self, track: &Arc<Track>) {
        let track = track.clone();
        let id = Some(track.id.clone());
        self.share_drawing(id, move |cover| crate::card::draw(&track, cover));
    }

    /// The same with the "Retrospectiva" in one picture.
    pub fn share_recap(&mut self, recap: &Recap, period: Period) {
        let told = crate::card::Told::new(recap, period);
        let best = recap.songs.first().and_then(|t| t.track.as_ref());
        let id = best.map(|t| t.id.clone());
        self.share_drawing(id, move |cover| crate::card::recap(&told, cover));
    }

    /// `draw` is given the cover of the track with this id.
    fn share_drawing(
        &mut self,
        id: Option<TrackId>,
        draw: impl FnOnce(Option<&[u8]>) -> Option<RgbImage> + Send + 'static,
    ) {
        if self.social.drawing.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let sources = self.sources();
        std::thread::spawn(move || {
            let cover = id.and_then(|id| sources.cover(&id));
            let card = draw(cover.as_deref());
            let _ = tx.send(card.map(|c| crate::card::png(&c)));
            bridge::repaint();
        });
        self.social.drawing = Some(rx);
        self.notify("Preparando o card…");
    }
}

/// The rows of the settings page.
pub fn settings(app: &mut App, ui: &mut Ui) {
    touch::heading(ui, "Compartilhar");
    let state = match LASTFM.get().map(LastFm::status) {
        Some(Status::Connected(user)) => format!("Registra o que você ouve · {user}"),
        _ => "Registrar no seu perfil o que você ouve".to_string(),
    };
    if choice(ui, Icon::Chart, "Last.fm", &state, false).clicked() {
        app.open(Sheet::LastFm);
    }
    let state = match &*party() {
        Some(_) => "Ligada: os amigos podem adicionar músicas",
        None => "Os amigos adicionam músicas pelo celular deles",
    };
    if choice(ui, Icon::People, "Fila compartilhada", state, false).clicked() {
        app.open(Sheet::Party);
    }
}

/// A field with its name over it and a button to paste, as the keyboard cannot do it here.
/// Returns whether the keyboard should come or go.
pub fn field(ui: &mut Ui, label: &str, text: &mut String, secret: bool) -> Option<bool> {
    ui.add_space(6.0);
    let name = ui.label(RichText::new(label).font(bold(15.0)));
    ui.horizontal(|ui| {
        let edit = egui::TextEdit::singleline(text)
            .password(secret)
            .char_limit(200)
            .font(body(17.0))
            .margin(vec2(14.0, 12.0))
            .desired_width(ui.available_width() - 58.0);
        let response = ui.add(edit).labelled_by(name.id);
        let paste = format!("Colar {label}");
        if icon_button(ui, Icon::Paste, 20.0, theme().text, &paste).clicked()
            && let Some(copied) = bridge::clipboard()
        {
            *text = copied.trim().chars().take(200).collect();
        }
        match (response.gained_focus(), response.lost_focus()) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    })
    .inner
}

pub fn lastfm_page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Last.fm");
    note(
        ui,
        "Registra no seu perfil o que você ouve aqui. Sem internet, guarda e envia depois.",
    );
    ui.add_space(12.0);
    let Some(fm) = LASTFM.get() else {
        return;
    };
    match fm.status() {
        Status::Connected(user) => {
            ui.label(RichText::new(format!("Conectado como {user}")).font(bold(17.0)));
            let waiting = fm.waiting();
            if waiting > 0 {
                let songs = count(waiting, "música espera", "músicas esperam");
                note(ui, &format!("{songs} a internet para ir ao Last.fm."));
            }
            ui.add_space(10.0);
            if pill(ui, "Desconectar", false).clicked() {
                fm.disconnect();
            }
            return;
        }
        Status::Asking => return spinner(ui, "Falando com o Last.fm…"),
        Status::Allow(page) => {
            note(
                ui,
                "Permita o sixhz na página do Last.fm que abriu no navegador. Depois volte aqui: \
                 a conexão termina sozinha.",
            );
            ui.add_space(10.0);
            if pill(ui, "Abrir a página de novo", true).clicked() {
                bridge::open_url(&page);
            }
            ui.add_space(6.0);
            if pill(ui, "Cancelar", false).clicked() {
                fm.disconnect();
            }
            return;
        }
        Status::Failed(text) => {
            ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
            ui.add_space(6.0);
        }
        Status::Off => {}
    }
    let key = field(ui, "API key", &mut app.social.key, false);
    let secret = field(ui, "Shared secret", &mut app.social.secret, true);
    if key.or(secret).is_some() {
        bridge::keyboard(key == Some(true) || secret == Some(true));
    }
    ui.add_space(14.0);
    let ready = lastfm::valid(&app.social.key) && lastfm::valid(&app.social.secret);
    ui.add_enabled_ui(ready, |ui| {
        if pill(ui, "Conectar", true).clicked() {
            bridge::keyboard(false);
            fm.connect(&app.social.key, &app.social.secret);
            app.social.secret.clear();
        }
    });
    ui.add_space(16.0);
    note(
        ui,
        "A chave é sua e gratuita: abra a página do Last.fm, preencha só o nome (pode ser sixhz), \
         copie a API key e o Shared secret e cole aqui. Eles ficam só neste celular.",
    );
    ui.add_space(8.0);
    if pill(ui, "Criar minha chave", false).clicked() {
        bridge::open_url(lastfm::NEW_KEY);
    }
}

pub fn party_page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Fila compartilhada");
    note(
        ui,
        "Os amigos no mesmo Wi-Fi procuram nas suas músicas pelo navegador do celular deles. Só \
         podem adicionar ao fim da fila.",
    );
    ui.add_space(12.0);
    if let Some(why) = &app.social.error {
        let text = format!("Não foi possível ligar: {why}");
        ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
        ui.add_space(8.0);
    }
    let open = (party().as_ref()).map(|p| {
        let address = bridge::wifi_address();
        (address.map(|a| p.link(&a)), p.guests())
    });
    let Some((link, guests)) = open else {
        if pill(ui, "Ligar a fila compartilhada", true).clicked() {
            app.set_party(true);
        }
        return;
    };
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(2));
    match link {
        Some(link) => {
            if app.social.code.as_ref().is_none_or(|c| c.0 != link) {
                app.social.code = qr::make(&link).map(|code| (link, code));
            }
            if let Some((_, code)) = &app.social.code {
                let side = ui.available_width().min(280.0);
                ui.vertical_centered(|ui| {
                    qr::paint(ui, code, side, "Código para abrir a fila compartilhada");
                });
            }
            ui.add_space(10.0);
            let here = match guests {
                0 => "Cada amigo aponta a câmera para o código.".to_string(),
                n => count(
                    n,
                    "pessoa com a página aberta",
                    "pessoas com a página aberta",
                ),
            };
            ui.label(RichText::new(here).font(body(16.0)));
        }
        None => {
            let text = "O celular não está em um Wi-Fi. Conecte-o à mesma rede dos seus amigos, ou \
                        ligue o roteador Wi-Fi do celular.";
            ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
        }
    }
    ui.add_space(12.0);
    if pill(ui, "Desligar", false).clicked() {
        app.set_party(false);
    }
}
