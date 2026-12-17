//! The sheet of the phone with the music servers of the listener: `servers.rs`.

use crate::app::{App, Sheet};
use crate::bridge;
use crate::icons::Icon;
use crate::pages::spinner;
use crate::servers::{Kind, Server, Status};
use crate::social::field;
use crate::touch::{self, chip, choice, icon_button, note, pill};
use crate::widgets::*;
use eframe::egui::{self, RichText, Ui};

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

/// The row of the settings page.
pub fn settings(app: &mut App, ui: &mut Ui) {
    let all = app.servers.list();
    let state = match all.len() {
        0 => "Navidrome, Jellyfin, WebDAV e pastas de rede".to_string(),
        n => count(n, "servidor", "servidores"),
    };
    if choice(ui, Icon::Pc, "Meus servidores", &state, false).clicked() {
        app.open(Sheet::Servers);
    }
}

fn failed(ui: &mut Ui, why: &str) {
    let text = RichText::new(format!("{why}.")).color(theme().accent);
    ui.add(egui::Label::new(text).wrap());
}

pub fn page(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Meus servidores");
    note(
        ui,
        "As músicas do servidor aparecem junto com as do celular e tocam pela rede, sem ocupar \
         espaço.",
    );
    for (server, status) in app.servers.list() {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let room = ui.available_width() - 112.0;
            ui.vertical(|ui| {
                ui.set_width(room);
                let name = RichText::new(server.label()).font(bold(16.0));
                ui.add(egui::Label::new(name).truncate());
                let state = match &status {
                    Status::Ready(n) => count(*n, "música", "músicas"),
                    Status::Reading(0) => "Lendo as músicas…".into(),
                    Status::Reading(n) => format!("Lendo… {}", count(*n, "música", "músicas")),
                    Status::Failed(_) => "Sem resposta".into(),
                };
                note(ui, &format!("{} · {state}", server.kind.name()));
            });
            let ink = theme().text;
            if icon_button(ui, Icon::Refresh, 20.0, ink, "Atualizar este servidor").clicked() {
                app.servers.refresh(&server.id);
            }
            if icon_button(ui, Icon::Close, 18.0, ink, "Remover este servidor").clicked() {
                app.servers.remove(&server.id);
            }
        });
        if let Status::Failed(why) = &status {
            failed(ui, why);
        }
    }
    ui.add_space(16.0);
    form(app, ui);
}

fn form(app: &mut App, ui: &mut Ui) {
    let state = app.servers.adding();
    let form = &mut app.server_form;
    if state.is_none() && std::mem::take(&mut form.waiting) {
        *form = Form::default();
    }
    if !form.open {
        form.open = pill(ui, "Adicionar servidor", true).clicked();
        return;
    }
    if matches!(state, Some(Ok(()))) {
        return spinner(
            ui,
            "Entrando e lendo as músicas. Com muitas, demora alguns minutos.",
        );
    }
    ui.horizontal_wrapped(|ui| {
        for kind in Kind::ALL {
            if chip(ui, kind.name(), form.kind == kind).clicked() {
                form.kind = kind;
            }
        }
    });
    note(ui, &format!("Exemplo: {}", form.kind.example()));
    let fields = [
        field(ui, "Endereço do servidor", &mut form.address, false),
        field(ui, "Usuário do servidor", &mut form.user, false),
        field(ui, "Senha do servidor", &mut form.password, true),
    ];
    // The one that gets the focus says more than the one that lost it.
    let keys = fields.into_iter().flatten().reduce(|a, b| a || b);
    if let Some(show) = keys {
        bridge::keyboard(show);
    }
    let typed = Server::new(form.kind, &form.address, &form.user);
    ui.add_space(8.0);
    if typed.as_ref().is_ok_and(|s| s.is_exposed()) {
        note(
            ui,
            "Este endereço é da internet e começa com http: a senha vai sem proteção. Use https \
             se o servidor tiver.",
        );
    }
    if let Some(Err(why)) = &state {
        failed(ui, why);
    }
    ui.add_space(8.0);
    let ready = !form.address.trim().is_empty();
    ui.horizontal(|ui| {
        ui.add_enabled_ui(ready, |ui| {
            if pill(ui, "Conectar", true).clicked() {
                bridge::keyboard(false);
                form.waiting = true;
                let password = form.password.clone();
                (app.servers).add(form.kind, &form.address, &form.user, password);
            }
        });
        if pill(ui, "Cancelar", false).clicked() {
            bridge::keyboard(false);
            *form = Form::default();
        }
    });
    ui.add_space(8.0);
    note(
        ui,
        "A senha fica no cofre do Android, só neste celular, e só vai para o seu servidor.",
    );
}
