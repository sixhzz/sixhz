//! The section of the settings of the PC with the music servers of the listener: `servers.rs`.

use crate::app::App;
use crate::pages::note;
use crate::servers::{Kind, Status};
use crate::widgets::*;
use eframe::egui::{self, Margin, RichText, Ui};

/// What is being written to add a server.
#[derive(Default)]
pub struct Form {
    open: bool,
    /// The last one asked for has not ended yet.
    waiting: bool,
    kind: Kind,
    address: String,
    user: String,
    password: String,
}

pub fn settings(app: &mut App, ui: &mut Ui) {
    ui.add_space(24.0);
    ui.label(RichText::new("Meus servidores").font(bold(16.0)));
    note(
        ui,
        "Toca as músicas do seu Navidrome, Subsonic, Jellyfin ou WebDAV junto com as deste \
         computador. Para uma pasta de rede do Windows, use Adicionar pasta, acima.",
    );
    ui.add_space(6.0);
    for (server, status) in app.servers.list() {
        ui.horizontal(|ui| {
            let ink = theme().muted;
            ui.label(RichText::new(icon::CLOUD).font(glyph(15.0)).color(ink));
            let room = ui.available_width() - 80.0;
            ui.scope(|ui| {
                ui.set_max_width(room);
                let text = format!("{} · {}", server.label(), server.kind.name());
                ui.add(egui::Label::new(text).truncate());
            });
            if icon_button(ui, icon::REFRESH, 12.0, ink, "Atualizar este servidor").clicked() {
                app.servers.refresh(&server.id);
            }
            if icon_button(ui, icon::CLOSE, 11.0, ink, "Remover este servidor").clicked() {
                app.servers.remove(&server.id);
            }
        });
        match status {
            Status::Ready(n) => note(ui, &count(n, "música", "músicas")),
            Status::Reading(0) => note(ui, "Lendo as músicas do servidor…"),
            Status::Reading(n) => {
                let songs = count(n, "música", "músicas");
                note(ui, &format!("Lendo as músicas do servidor… {songs}"));
            }
            Status::Failed(why) => {
                let text = RichText::new(format!("{why}.")).color(theme().accent);
                ui.add(egui::Label::new(text).wrap());
            }
        }
    }
    form(app, ui);
}

fn form(app: &mut App, ui: &mut Ui) {
    let state = app.servers.adding();
    let form = &mut app.server_form;
    if state.is_none() && std::mem::take(&mut form.waiting) {
        *form = Form::default();
    }
    if !form.open {
        form.open = secondary_button(ui, icon::ADD, "Adicionar servidor").clicked();
        return;
    }
    let busy = matches!(state, Some(Ok(())));
    let mut enter = false;
    ui.add_enabled_ui(!busy, |ui| {
        ui.horizontal(|ui| {
            for kind in Kind::ALL.into_iter().filter(|k| *k != Kind::Smb) {
                ui.radio_value(&mut form.kind, kind, kind.name());
            }
        });
        ui.add_space(4.0);
        let example = form.kind.example();
        for (label, text, hint, secret) in [
            ("Endereço do servidor", &mut form.address, example, false),
            ("Usuário do servidor", &mut form.user, "", false),
            ("Senha do servidor", &mut form.password, "", true),
        ] {
            let name = ui.label(RichText::new(label).font(bold(13.0)));
            let edit = egui::TextEdit::singleline(text)
                .password(secret)
                .hint_text(hint)
                .margin(Margin::symmetric(10, 7))
                .desired_width(360.0);
            let field = ui.add(edit).labelled_by(name.id);
            enter |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(4.0);
        }
    });
    let typed = crate::servers::Server::new(form.kind, &form.address, &form.user);
    if typed.as_ref().is_ok_and(|s| s.is_exposed()) {
        note(
            ui,
            "Este endereço é da internet e começa com http: a senha vai sem proteção. Use https \
             se o servidor tiver.",
        );
    }
    if let Some(Err(why)) = &state {
        let text = RichText::new(format!("{why}.")).color(theme().accent);
        ui.add(egui::Label::new(text).wrap());
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if busy {
            ui.add(egui::Spinner::new().size(16.0).color(theme().accent));
            let text = "Entrando e lendo as músicas. Com muitas, demora alguns minutos.";
            ui.label(RichText::new(text).color(theme().muted));
            return;
        }
        let ready = !form.address.trim().is_empty();
        ui.add_enabled_ui(ready, |ui| {
            enter |= primary_button(ui, "", "Conectar").clicked();
        });
        if secondary_button(ui, "", "Cancelar").clicked() {
            *form = Form::default();
            enter = false;
        }
        if enter && ready {
            form.waiting = true;
            let password = form.password.clone();
            (app.servers).add(form.kind, &form.address, &form.user, password);
        }
    });
    note(
        ui,
        "A senha fica no Gerenciador de Credenciais do Windows e só vai para o seu servidor.",
    );
}
