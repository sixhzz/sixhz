//! What the PC shows of the things to share: the account of Last.fm, the shared queue and the
//! card of a song. What they do is in `lastfm.rs`, `party.rs` and `card.rs`.

use crate::app::App;
use crate::lastfm::{self, Account, LastFm, Status, Ways};
use crate::library::Track;
use crate::listens::{Period, Recap};
use crate::pages::note;
use crate::party::Party;
use crate::qr::{self, Qr};
use crate::source::TrackId;
use crate::widgets::*;
use eframe::egui::{self, ColorImage, Context, RichText, TextureHandle, Ui, vec2};
use image::RgbImage;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

const VAULT: &str = if cfg!(test) { "sixhz-test" } else { "sixhz" };

fn entry() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(VAULT, "lastfm")
}

/// The account of Last.fm, kept by Windows with the other credentials.
fn saved_account() -> Option<Account> {
    let text = entry().ok()?.get_password().ok()?;
    serde_json::from_str(&text).ok()
}

fn keep_account(account: Option<&Account>) {
    let done = entry().and_then(|e| match account {
        Some(a) => e.set_password(&serde_json::to_string(a).unwrap_or_default()),
        None => match e.delete_credential() {
            Err(keyring::Error::NoEntry) => Ok(()),
            other => other,
        },
    });
    if let Err(e) = done {
        crate::log::write(&format!("could not keep the account of Last.fm: {e}"));
    }
}

#[derive(Default)]
pub struct Social {
    pub lastfm: Option<LastFm>,
    /// What is being typed.
    key: String,
    secret: String,
    /// The page that was opened for the listener to allow the app.
    opened: String,
    party: Option<Shared>,
    party_error: Option<String>,
    /// The code of the shared queue is shown over the queue too.
    pub show_party: bool,
    card: Option<Card>,
}

struct Shared {
    party: Party,
    asked: Receiver<(Arc<Track>, String)>,
    code: Option<(String, Qr)>,
}

struct Card {
    /// Of the file, when it is saved.
    name: String,
    drawing: Option<Receiver<Option<RgbImage>>>,
    drawn: Option<(RgbImage, TextureHandle)>,
    saving: Option<Receiver<Option<String>>>,
}

impl App {
    /// Opens the account of Last.fm, and follows what the guests of the queue ask for.
    pub fn tick_social(&mut self, ctx: &Context) {
        let on = !self.settings.basic;
        if self.social.lastfm.is_none() && on && !cfg!(test) {
            self.start_lastfm(ctx, saved_account());
        }
        if let Some(fm) = &self.social.lastfm {
            fm.set_on(on);
            let current = self.player.current();
            let playing = self.player.is_playing();
            fm.playing(current.as_ref().map(|e| (&*e.track, e.uid)), playing);
            if let Status::Allow(page) = fm.status()
                && page != self.social.opened
            {
                ctx.open_url(egui::OpenUrl::new_tab(&page));
                self.social.opened = page;
            }
        }
        if !on {
            self.social.party = None;
        }
        let Some(shared) = &self.social.party else {
            return;
        };
        shared.party.follow(&[&self.lib]);
        let entries = self.player.entries();
        let now = self.player.current().map(|e| e.uid);
        let at = entries.iter().position(|e| Some(e.uid) == now).unwrap_or(0);
        let coming = entries.iter().skip(at).map(|e| &*e.track);
        shared.party.publish(coming);
        let asked: Vec<_> = shared.asked.try_iter().collect();
        for (track, by) in asked {
            self.notify(format!("{by} pôs “{}” na fila", track.title));
            self.player.enqueue(vec![track]);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    pub fn start_lastfm(&mut self, ctx: &Context, account: Option<Account>) {
        let ctx = ctx.clone();
        let ways = Ways {
            post: Box::new(|form| crate::web::post(lastfm::API, form)),
            keep: Box::new(keep_account),
            news: Box::new(move || ctx.request_repaint()),
        };
        let dir = self.store.dir().to_path_buf();
        self.social.lastfm = Some(LastFm::start(&dir, account, true, ways));
    }

    /// Turns the shared queue on, or off.
    pub fn set_party(&mut self, ctx: &Context, on: bool) {
        (self.social.party, self.social.party_error) = (None, None);
        if !on {
            return;
        }
        let Some(key) = crate::remote::random_key() else {
            return;
        };
        let (tx, asked) = mpsc::channel();
        let (woken, sources) = (ctx.clone(), self.sources());
        let add = move |track, by: &str| {
            let _ = tx.send((track, by.to_string()));
            woken.request_repaint();
        };
        let cover = move |t: &Track| crate::card::small(&sources.cover(&t.id)?, 160);
        let address = if cfg!(test) {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let key = crate::remote::to_hex(&key)[..20].to_string();
        match Party::start(address, key, add, cover) {
            Ok(party) => {
                self.social.party = Some(Shared {
                    party,
                    asked,
                    code: None,
                });
            }
            Err(e) => self.social.party_error = Some(e.to_string()),
        }
    }

    /// The window with the card of `track`.
    pub fn open_card(&mut self, ctx: &Context, track: Arc<Track>) {
        let (name, id) = (track.title.clone(), Some(track.id.clone()));
        self.draw_card(ctx, name, id, move |cover| crate::card::draw(&track, cover));
    }

    /// The window with the "Retrospectiva" in one picture.
    pub fn open_recap_card(&mut self, ctx: &Context, recap: &Recap, period: Period) {
        let told = crate::card::Told::new(recap, period);
        let name = format!("Retrospectiva de {}", told.period);
        let best = recap.songs.first().and_then(|t| t.track.as_ref());
        let id = best.map(|t| t.id.clone());
        self.draw_card(ctx, name, id, move |cover| crate::card::recap(&told, cover));
    }

    /// `draw` is given the cover of the track with this id.
    fn draw_card(
        &mut self,
        ctx: &Context,
        name: String,
        id: Option<TrackId>,
        draw: impl FnOnce(Option<&[u8]>) -> Option<RgbImage> + Send + 'static,
    ) {
        let (tx, drawing) = mpsc::channel();
        let (sources, ctx) = (self.sources(), ctx.clone());
        std::thread::spawn(move || {
            let cover = id.and_then(|id| sources.cover(&id));
            let _ = tx.send(draw(cover.as_deref()));
            ctx.request_repaint();
        });
        self.social.card = Some(Card {
            name,
            drawing: Some(drawing),
            drawn: None,
            saving: None,
        });
    }

    pub fn card_window(&mut self, ctx: &Context) {
        let Some(mut card) = self.social.card.take() else {
            return;
        };
        if let Some(Ok(drawn)) = card.drawing.as_ref().map(Receiver::try_recv) {
            card.drawing = None;
            let Some(image) = drawn else {
                self.notify("Não foi possível criar o card");
                return;
            };
            let shown = picture(&image);
            let texture = ctx.load_texture("card", shown, egui::TextureOptions::LINEAR);
            card.drawn = Some((image, texture));
        }
        if let Some(Ok(text)) = card.saving.as_ref().map(Receiver::try_recv) {
            card.saving = None;
            if let Some(text) = text {
                self.notify(text);
            }
        }
        let mut open = true;
        egui::Window::new("Compartilhar")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let high = (ctx.content_rect().height() - 190.0).clamp(240.0, 560.0);
                let size = vec2(high * 9.0 / 16.0, high);
                match &card.drawn {
                    Some((_, texture)) => {
                        let image = egui::Image::new((texture.id(), size)).corner_radius(10.0);
                        ui.vertical_centered(|ui| ui.add(image));
                    }
                    None => {
                        ui.allocate_ui(size, |ui| {
                            ui.centered_and_justified(|ui| ui.add(egui::Spinner::new()));
                        });
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let Some((image, _)) = &card.drawn else {
                        return;
                    };
                    let free = card.saving.is_none();
                    ui.add_enabled_ui(free, |ui| {
                        if primary_button(ui, icon::DOWNLOAD, "Salvar imagem").clicked() {
                            card.saving = Some(save(ctx, image.clone(), &card.name));
                        }
                    });
                    if secondary_button(ui, icon::COPY, "Copiar").clicked() {
                        ctx.copy_image(picture(image));
                        self.notify("Card copiado. É só colar na conversa ou no post.");
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        if open {
            self.social.card = Some(card);
        }
    }
}

fn picture(image: &RgbImage) -> ColorImage {
    let size = [image.width() as usize, image.height() as usize];
    ColorImage::from_rgb(size, image.as_raw())
}

/// Asks where, and saves it there. Gives what to tell the listener.
fn save(ctx: &Context, image: RgbImage, name: &str) -> Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    let plain = |c: char| {
        if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
            ' '
        } else {
            c
        }
    };
    let name: String = name.chars().map(plain).take(80).collect();
    std::thread::spawn(move || {
        let file = rfd::FileDialog::new()
            .set_title("Salvar o card")
            .add_filter("Imagem PNG", &["png"])
            .set_file_name(format!("{}.png", name.trim()))
            .save_file();
        let told = file.map(
            |path| match std::fs::write(&path, crate::card::png(&image)) {
                Ok(()) => format!("Card salvo em {}", folder_of(&path)),
                Err(e) => format!("Não foi possível salvar o card: {e}"),
            },
        );
        let _ = tx.send(told);
        ctx.request_repaint();
    });
    rx
}

fn folder_of(path: &Path) -> String {
    let folder = path.parent().and_then(Path::file_name);
    folder.map_or_else(String::new, |f| f.to_string_lossy().into_owned())
}

/// The section of Last.fm on the settings page.
pub fn lastfm_settings(app: &mut App, ui: &mut Ui) {
    topic(ui, "Last.fm");
    note(
        ui,
        "Registra no seu perfil o que você ouve aqui. Sem internet, guarda e envia depois.",
    );
    ui.add_space(8.0);
    let Some(fm) = &app.social.lastfm else {
        return;
    };
    match fm.status() {
        Status::Connected(user) => {
            let text = format!("Conectado como {user}");
            ui.label(RichText::new(text).font(bold(14.5)));
            let waiting = fm.waiting();
            if waiting > 0 {
                let songs = count(waiting, "música espera", "músicas esperam");
                note(ui, &format!("{songs} a internet para ir ao Last.fm."));
            }
            ui.add_space(6.0);
            if secondary_button(ui, "", "Desconectar").clicked() {
                fm.disconnect();
            }
            return;
        }
        Status::Asking => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0).color(theme().accent));
                ui.label(RichText::new("Falando com o Last.fm…").color(theme().muted));
            });
            return;
        }
        Status::Allow(page) => {
            note(
                ui,
                "Permita o sixhz na página do Last.fm que abriu no navegador. Depois volte aqui: \
                 a conexão termina sozinha.",
            );
            ui.hyperlink_to("Abrir a página de novo", page);
            ui.add_space(6.0);
            if secondary_button(ui, "", "Cancelar").clicked() {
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
    let mut connect = false;
    for (label, text, secret) in [
        ("API key", &mut app.social.key, false),
        ("Shared secret", &mut app.social.secret, true),
    ] {
        let name = ui.label(RichText::new(label).font(bold(13.0)));
        let edit = egui::TextEdit::singleline(text)
            .password(secret)
            .char_limit(40)
            .margin(egui::Margin::symmetric(10, 7))
            .desired_width(320.0);
        let field = ui.add(edit).labelled_by(name.id);
        connect |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.add_space(4.0);
    }
    let ready = lastfm::valid(&app.social.key) && lastfm::valid(&app.social.secret);
    ui.add_space(4.0);
    ui.add_enabled_ui(ready, |ui| {
        connect |= primary_button(ui, "", "Conectar").clicked();
    });
    if connect && ready {
        fm.connect(&app.social.key, &app.social.secret);
        app.social.secret.clear();
    }
    ui.add_space(8.0);
    note(
        ui,
        "A chave é sua e gratuita: abra a página do Last.fm, preencha só o nome (pode ser sixhz) \
         e copie a API key e o Shared secret. Eles ficam no Gerenciador de Credenciais do Windows.",
    );
    ui.hyperlink_to("Criar minha chave no Last.fm", lastfm::NEW_KEY);
}

/// The section of the shared queue on the settings page.
pub fn party_settings(app: &mut App, ui: &mut Ui) {
    topic(ui, "Fila compartilhada");
    let mut on = app.social.party.is_some();
    let text = "Deixar os amigos adicionarem músicas à fila";
    if ui.checkbox(&mut on, text).clicked() {
        app.set_party(ui.ctx(), on);
    }
    note(
        ui,
        "Eles procuram nas suas músicas pelo navegador do celular, no mesmo Wi-Fi, e só podem \
         adicionar ao fim da fila. Desliga sozinha quando o sixhz fecha.",
    );
    if let Some(why) = &app.social.party_error {
        let text = format!("Não foi possível ligar a fila compartilhada: {why}");
        ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
    }
    let Some(shared) = &mut app.social.party else {
        return;
    };
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    ui.add_space(12.0);
    let Some(address) = crate::remote::lan_address() else {
        let text = "Este computador não está em uma rede. Conecte-o ao Wi-Fi ou a um cabo.";
        ui.add(egui::Label::new(RichText::new(text).color(theme().accent)).wrap());
        return;
    };
    let link = shared.party.link(&address.to_string());
    if shared.code.as_ref().is_none_or(|c| c.0 != link) {
        shared.code = qr::make(&link).map(|code| (link.clone(), code));
    }
    let beside = |ui: &mut Ui, show: &mut dyn FnMut(&mut Ui)| {
        // Beside the queue there is only room for one under the other.
        if ui.available_width() > 400.0 {
            ui.horizontal_top(show);
        } else {
            ui.vertical(show);
        }
    };
    beside(ui, &mut |ui| {
        if let Some((_, code)) = &shared.code {
            qr::paint(ui, code, 176.0, "Código para abrir a fila compartilhada");
            ui.add_space(if ui.layout().is_horizontal() {
                18.0
            } else {
                4.0
            });
        }
        let room = ui.available_width() - 2.0 * ui.spacing().item_spacing.x;
        ui.vertical(|ui| {
            ui.set_max_width(room);
            let text = "Cada amigo aponta a câmera do celular para o código.";
            ui.add(egui::Label::new(RichText::new(text).size(14.5)).wrap());
            ui.add_space(8.0);
            let here = match shared.party.guests() {
                0 => "Ninguém com a página aberta agora".to_string(),
                n => count(
                    n,
                    "pessoa com a página aberta",
                    "pessoas com a página aberta",
                ),
            };
            ui.label(RichText::new(here).color(theme().muted));
            ui.add_space(8.0);
            if secondary_button(ui, icon::COPY, "Copiar o link").clicked() {
                ui.ctx().copy_text(link.clone());
            }
        });
    });
}
