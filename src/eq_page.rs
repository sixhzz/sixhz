//! The "Equalizador" page.

use crate::app::App;
use crate::crossfeed::Crossfeed;
use crate::eq::{
    BANDS, COUNT, Equalizer, FEELINGS, Filter, HERTZ, Kind, LIMIT, Mode, PREAMP, PRESETS,
    Parametric, Preset, Q, decibels, decimal, hertz, kind_name, parse_decimal, profile_name,
    read_autoeq, side,
};
use crate::widgets::*;
use eframe::egui::{
    self, Align2, DragValue, Label, Rect, RichText, ScrollArea, Sense, Ui, Vec2, WidgetInfo, pos2,
    vec2,
};
use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

/// The AutoEQ profile being chosen, and what went wrong with the last one.
#[derive(Default)]
pub struct Import {
    /// Shows the controls that name what is heard instead of those of the mode.
    feel: bool,
    /// None when the dialog was closed without a choice.
    chosen: Option<Receiver<Option<Result<Parametric, String>>>>,
    error: Option<String>,
    /// Takes the place of the dialog in tests.
    #[cfg(test)]
    pub fake: Option<std::path::PathBuf>,
}

impl Import {
    fn start(&mut self) {
        if self.chosen.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.chosen = Some(rx);
        #[cfg(test)]
        if let Some(path) = self.fake.take() {
            let _ = tx.send(Some(load(&path)));
            return;
        }
        // The dialog blocks, so it gets its own thread and playback goes on.
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Escolha o perfil do AutoEQ")
                .add_filter("Perfil do AutoEQ", &["txt"])
                .pick_file();
            let _ = tx.send(file.map(|f| load(&f)));
        });
    }
}

fn load(path: &Path) -> Result<Parametric, String> {
    let mut text = String::new();
    // A profile is a few lines: a huge file is surely something else.
    let read = std::fs::File::open(path).and_then(|f| f.take(1 << 20).read_to_string(&mut text));
    let found = read.ok().and_then(|_| read_autoeq(&text));
    let name = profile_name(path);
    let mut p = found.ok_or_else(|| {
        format!("“{name}” não parece um perfil do AutoEQ. Escolha o arquivo ParametricEQ.txt.")
    })?;
    p.name = name;
    Ok(p)
}

impl App {
    pub fn poll_profile(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.profile.chosen else {
            return;
        };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            Ok(Some(Ok(parametric))) => {
                self.profile = Import::default();
                let mut e = self.settings.equalizer.clone();
                (e.on, e.mode, e.parametric) = (true, Mode::Parametric, parametric);
                self.set_equalizer(e);
            }
            Ok(Some(Err(error))) => {
                self.profile.chosen = None;
                self.profile.error = Some(error);
            }
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => self.profile.chosen = None,
        }
    }

    pub fn equalizer_page(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Equalizador").font(serif(32.0)));
        ui.add_space(4.0);
        let mut e = self.settings.equalizer.clone();
        let error = self.profile.error.clone();
        let mut import = false;
        let mut gone = None;
        ScrollArea::vertical()
            .id_salt("equalizer")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(760.0));
                ui.checkbox(&mut e.on, "Ligar o equalizador");
                ui.add_space(8.0);
                modes(ui, &mut e, &mut self.profile.feel);
                ui.add_space(6.0);
                if !self.settings.presets.is_empty() {
                    gone = saved(ui, &self.settings.presets, &mut e);
                    ui.add_space(6.0);
                }
                let text = match e.mode {
                    _ if self.profile.feel => {
                        feelings(ui, &mut e);
                        "Diga o que falta no som em vez de mexer em frequências. Soma com o \
                         gráfico ou o paramétrico, o que estiver em uso. Clique duas vezes em um \
                         controle para zerar."
                    }
                    Mode::Graphic => {
                        presets(ui, &mut e);
                        ui.add_space(6.0);
                        faders(ui, &mut e);
                        "Quando você aumenta uma frequência, o volume geral baixa um pouco para o \
                         som não distorcer. Clique duas vezes em um controle para zerar."
                    }
                    Mode::Parametric => {
                        import = profile(ui, &e, error.as_deref());
                        ui.add_space(10.0);
                        curve(ui, &e);
                        ui.add_space(10.0);
                        filters(ui, &mut e);
                        "Um perfil do AutoEQ corrige o som de um fone. Baixe o arquivo \
                         ParametricEQ.txt do seu fone e importe aqui. Se a soma passar do \
                         limite, o volume geral baixa o necessário para o som não distorcer."
                    }
                };
                ui.add_space(8.0);
                ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
                ui.add_space(14.0);
                self.effect_part(ui);
                ui.add_space(14.0);
                balance(ui, &mut e);
                ui.add_space(14.0);
                crossfeed(ui, &mut e);
                ui.add_space(14.0);
                self.loudness_part(ui);
                ui.add_space(14.0);
                self.own_equalizer_part(ui);
                ui.add_space(14.0);
                self.room_part(ui);
                ui.add_space(14.0);
                self.speakers_part(ui);
                ui.add_space(20.0);
            });
        if import {
            self.profile.start();
        }
        if let Some(i) = gone {
            self.settings.presets.remove(i);
            self.changed();
        }
        if e != self.settings.equalizer {
            self.set_equalizer(e);
        }
    }
}

/// The controls that name what is heard instead of a frequency.
fn feelings(ui: &mut Ui, e: &mut Equalizer) {
    for (i, feeling) in FEELINGS.iter().enumerate() {
        ui.horizontal(|ui| {
            let side = |ui: &mut Ui, width, text: &str, ink, align| {
                let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
                let at = align_at(rect, align);
                ui.painter().text(at, align, text, body(14.0), ink);
            };
            side(ui, 70.0, feeling.name, theme().text, Align2::LEFT_CENTER);
            side(ui, 120.0, feeling.less, theme().muted, Align2::RIGHT_CENTER);
            let width = (ui.available_width() - 150.0).clamp(160.0, 380.0);
            let label = format!("{}: de {} a {}", feeling.name, feeling.less, feeling.more);
            let label = label.to_lowercase();
            if let Some(new) = slide(ui, width, e.feel[i], &label) {
                // Moving one means wanting to hear it.
                (e.feel[i], e.on) = (new, true);
            }
            side(ui, 120.0, feeling.more, theme().muted, Align2::LEFT_CENTER);
        });
    }
    let moved = e.feel.iter().any(|&part| part != 0.0);
    ui.add_enabled_ui(moved, |ui| {
        if secondary_button(ui, icon::REFRESH, "Zerar a sensação").clicked() {
            e.feel = Default::default();
        }
    });
}

fn align_at(rect: Rect, align: Align2) -> egui::Pos2 {
    if align == Align2::RIGHT_CENTER {
        rect.right_center()
    } else {
        rect.left_center()
    }
}

fn modes(ui: &mut Ui, e: &mut Equalizer, feel: &mut bool) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let ink = if *feel { theme().text } else { theme().muted };
        let text = RichText::new("Sensação").font(bold(16.0)).color(ink);
        if ui.selectable_label(*feel, text).clicked() {
            *feel = true;
        }
        for (mode, name) in [
            (Mode::Graphic, "Gráfico"),
            (Mode::Parametric, "Paramétrico"),
        ] {
            let chosen = e.mode == mode && !*feel;
            let ink = if chosen { theme().text } else { theme().muted };
            let text = RichText::new(name).font(bold(16.0)).color(ink);
            if ui.selectable_label(chosen, text).clicked() {
                (e.mode, *feel) = (mode, false);
            }
        }
    });
}

/// The ones with a name, which the phone also has. Gives the one to take out.
fn saved(ui: &mut Ui, presets: &[Preset], e: &mut Equalizer) -> Option<usize> {
    let mut gone = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Salvos").color(theme().muted));
        for (i, preset) in presets.iter().enumerate() {
            let chosen = e.on && preset.is(e);
            let ink = if chosen { theme().text } else { theme().muted };
            let text = RichText::new(&preset.name).font(bold(14.0)).color(ink);
            let label = ui.selectable_label(chosen, text);
            if label.clicked() {
                preset.apply(e);
            }
            label.context_menu(|ui| {
                if ui.button("Excluir").clicked() {
                    gone = Some(i);
                }
            });
        }
    });
    gone
}

fn presets(ui: &mut Ui, e: &mut Equalizer) {
    ui.horizontal_wrapped(|ui| {
        for (name, bands) in PRESETS {
            let chosen = e.on && e.bands == bands;
            let ink = if chosen { theme().text } else { theme().muted };
            let text = RichText::new(name).font(bold(14.0)).color(ink);
            if ui.selectable_label(chosen, text).clicked() {
                e.bands = bands;
                e.on = true;
            }
        }
    });
}

/// The import button, and where the filters came from. True when the button was clicked.
fn profile(ui: &mut Ui, e: &Equalizer, error: Option<&str>) -> bool {
    let mut import = false;
    ui.horizontal_wrapped(|ui| {
        import = secondary_button(ui, icon::FOLDER, "Importar perfil AutoEQ…").clicked();
        ui.add_space(8.0);
        let name = &e.parametric.name;
        if name.is_empty() {
            ui.label(RichText::new("Nenhum perfil importado").color(theme().muted));
        } else {
            ui.label(RichText::new("Perfil").color(theme().muted));
            ui.label(RichText::new(name).font(bold(15.0)));
        }
    });
    if let Some(error) = error {
        ui.add(Label::new(RichText::new(error).color(theme().gold)).wrap());
    }
    import
}

/// The curve of all the filters together, from 20 Hz to 20 kHz.
fn curve(ui: &mut Ui, e: &Equalizer) {
    let size = vec2(ui.available_width(), 190.0);
    let (panel, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(panel, 12.0, theme().surface);
    let plot = Rect::from_min_max(panel.min + vec2(44.0, 16.0), panel.max - vec2(18.0, 30.0));
    let x = |hz: f32| plot.left() + (hz / 20.0).log10().clamp(0.0, 3.0) / 3.0 * plot.width();
    // A little more than the limit, so a full boost does not touch the edge.
    let y = |db: f32| plot.center().y - (db / 15.0).clamp(-1.0, 1.0) * plot.height() / 2.0;
    let small = body(12.0);
    for db in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        let ink = if db == 0.0 {
            theme().muted
        } else {
            theme().line
        };
        p.hline(plot.x_range(), y(db), egui::Stroke::new(1.0, ink));
        let at = pos2(plot.left() - 10.0, y(db));
        p.text(
            at,
            Align2::RIGHT_CENTER,
            decibels(db),
            small.clone(),
            theme().muted,
        );
    }
    for hz in [20.0, 100.0, 1000.0, 10_000.0, 20_000.0] {
        p.vline(x(hz), plot.y_range(), egui::Stroke::new(1.0, theme().line));
        let at = pos2(x(hz), plot.bottom() + 8.0);
        p.text(
            at,
            Align2::CENTER_TOP,
            hertz(hz),
            small.clone(),
            theme().muted,
        );
    }
    let color = if e.on { theme().accent } else { theme().muted };
    let sum = |hz: f64| e.parametric.decibels_at(hz) + e.feeling_at(hz);
    let at = |hz: f32| pos2(x(hz), y(sum(f64::from(hz)) as f32));
    let line = (0..=160).map(|i| at(20.0 * 1000f32.powf(i as f32 / 160.0)));
    p.add(egui::Shape::line(
        line.collect(),
        egui::Stroke::new(2.5, color),
    ));
    for f in e
        .parametric
        .filters
        .iter()
        .filter(|f| (20.0..=20_000.0).contains(&f.hz))
    {
        p.circle_filled(at(f.hz), 4.5, theme().text);
    }
}

fn filters(ui: &mut Ui, e: &mut Equalizer) {
    let mut gone = None;
    let p = &mut e.parametric;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Pré-amplificação").font(bold(15.0)));
        let preamp = DragValue::new(&mut p.preamp)
            .range(PREAMP)
            .speed(0.1)
            .suffix(" dB")
            .custom_formatter(|v, _| decimal(v, 1))
            .custom_parser(parse_decimal);
        ui.add(preamp);
    });
    ui.add_space(8.0);
    let muted = |text: &str| RichText::new(text).color(theme().muted);
    egui::Grid::new("filters")
        .num_columns(6)
        .spacing([14.0, 8.0])
        .show(ui, |ui| {
            if !p.filters.is_empty() {
                for title in ["", "Tipo", "Frequência", "Ganho", "Q", ""] {
                    ui.label(muted(title));
                }
                ui.end_row();
            }
            for (i, f) in p.filters.iter_mut().enumerate() {
                ui.label(muted(&(i + 1).to_string()));
                filter_row(ui, i, f);
                let label = format!("Remover o filtro {}", i + 1);
                if icon_button(ui, icon::DELETE, 14.0, theme().muted, &label).clicked() {
                    gone = Some(i);
                }
                ui.end_row();
            }
        });
    if let Some(i) = gone {
        p.filters.remove(i);
    }
    if p.filters.len() < COUNT {
        ui.add_space(8.0);
        if secondary_button(ui, icon::ADD, "Adicionar filtro").clicked() {
            p.filters.push(Filter::default());
            // Adding a filter means wanting to hear it.
            e.on = true;
        }
    }
}

fn filter_row(ui: &mut Ui, i: usize, f: &mut Filter) {
    egui::ComboBox::from_id_salt(("kind", i))
        .selected_text(kind_name(f.kind))
        .width(110.0)
        .show_ui(ui, |ui| {
            for kind in [Kind::Peak, Kind::LowShelf, Kind::HighShelf] {
                ui.selectable_value(&mut f.kind, kind, kind_name(kind));
            }
        });
    let speed = f.hz.max(10.0) * 0.005;
    ui.add(
        DragValue::new(&mut f.hz)
            .range(HERTZ)
            .speed(speed)
            .suffix(" Hz")
            .custom_formatter(|v, _| decimal(v, 0))
            .custom_parser(parse_decimal),
    );
    ui.add(
        DragValue::new(&mut f.gain)
            .range(-LIMIT..=LIMIT)
            .speed(0.1)
            .suffix(" dB")
            .custom_formatter(|v, _| {
                let sign = if v > 0.0 { "+" } else { "" };
                format!("{sign}{}", decimal(v, 1))
            })
            .custom_parser(parse_decimal),
    );
    ui.add(
        DragValue::new(&mut f.q)
            .range(Q)
            .speed(0.01)
            .custom_formatter(|v, _| decimal(v, 2))
            .custom_parser(parse_decimal),
    )
    .on_hover_text("Quanto maior, mais estreito");
}

fn faders(ui: &mut Ui, e: &mut Equalizer) {
    let size = vec2(ui.available_width(), 248.0);
    let (panel, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(panel, 12.0, theme().surface);
    let width = (panel.width() - 24.0) / COUNT as f32;
    let (top, bottom) = (panel.top() + 46.0, panel.bottom() - 46.0);
    let middle = (top + bottom) / 2.0;
    let zero = egui::Stroke::new(1.0, theme().line);
    let across = panel.x_range().shrink(16.0);
    ui.painter().hline(across, middle, zero);
    for i in 0..COUNT {
        let x = panel.left() + 12.0 + width * (i as f32 + 0.5);
        let hit = Rect::from_min_max(
            pos2(x - width / 2.0, top - 14.0),
            pos2(x + width / 2.0, bottom + 14.0),
        );
        let id = ui.scope_id().with(("band", i));
        let response = ui.interact(hit, id, Sense::click_and_drag());
        let value = &mut e.bands[i];
        if response.double_clicked() {
            *value = 0.0;
        } else if (response.dragged() || response.clicked())
            && let Some(p) = response.interact_pointer_pos()
        {
            let part = ((middle - p.y) / (middle - top)).clamp(-1.0, 1.0);
            // Half a decibel at a time, and zero is easy to hit.
            let new = (part * LIMIT * 2.0).round() / 2.0;
            *value = if new.abs() <= 0.5 { 0.0 } else { new };
            // Moving a band means wanting to hear it.
            e.on = true;
        }
        let steps = arrow_steps(ui, &response, Arrows::Vertical);
        if steps != 0.0 {
            *value = (*value + steps / 2.0).clamp(-LIMIT, LIMIT);
            e.on = true;
        }
        let strong = e.on;
        let y = middle - *value / LIMIT * (middle - top);
        let track = Rect::from_min_max(pos2(x - 2.0, top), pos2(x + 2.0, bottom));
        let p = ui.painter();
        p.rect_filled(track, 2.0, theme().hover.lerp_to_gamma(theme().line, 0.6));
        let color = if strong {
            theme().accent
        } else {
            theme().muted
        };
        let (from, to) = (y.min(middle), y.max(middle));
        let filled = Rect::from_min_max(pos2(x - 2.0, from), pos2(x + 2.0, to));
        p.rect_filled(filled, 2.0, color);
        let active = response.hovered() || response.dragged() || response.has_focus();
        let radius = if active { 9.0 } else { 7.5 };
        let knob = if strong { theme().text } else { theme().muted };
        p.circle_filled(pos2(x, y), radius, knob);
        let ink = if strong && *value != 0.0 {
            theme().text
        } else {
            theme().muted
        };
        let at = pos2(x, panel.top() + 12.0);
        p.text(at, Align2::CENTER_TOP, decibels(*value), bold(13.0), ink);
        let at = pos2(x, panel.bottom() - 12.0);
        let name = hertz(BANDS[i]);
        p.text(at, Align2::CENTER_BOTTOM, &name, body(13.0), theme().muted);
        focus_ring(ui, &response, hit.shrink2(vec2(4.0, 0.0)), 8.0);
        let label = format!("Faixa de {name} Hz");
        let shown = *value as f64;
        response.widget_info(|| WidgetInfo::slider(true, shown, &label));
        response.on_hover_cursor(egui::CursorIcon::ResizeVertical);
    }
}

fn balance(ui: &mut Ui, e: &mut Equalizer) {
    ui.label(RichText::new("Balanço").font(bold(16.0)));
    ui.horizontal(|ui| {
        ui.label(RichText::new("Esquerda").color(theme().muted));
        let width = (ui.available_width() - 190.0).clamp(160.0, 380.0);
        if let Some(new) = slide(ui, width, e.balance, "Balanço") {
            e.balance = new;
        }
        ui.label(RichText::new("Direita").color(theme().muted));
        ui.add_space(8.0);
        ui.label(side(e.balance));
    });
}

/// A slider from -1 to 1 with its zero in the middle. Gives the new place when it moves.
fn slide(ui: &mut Ui, width: f32, now: f32, label: &str) -> Option<f32> {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(width - 18.0, 4.0));
    let mut new = now;
    if response.double_clicked() {
        new = 0.0;
    } else if (response.dragged() || response.clicked())
        && let Some(p) = response.interact_pointer_pos()
    {
        let part = (p.x - track.center().x) / (track.width() / 2.0);
        new = (part.clamp(-1.0, 1.0) * 20.0).round() / 20.0;
        // Zero is easy to hit.
        if new.abs() <= 0.05 {
            new = 0.0;
        }
    }
    let steps = arrow_steps(ui, &response, Arrows::Horizontal);
    if steps != 0.0 {
        new = ((new * 20.0 + steps).round() / 20.0).clamp(-1.0, 1.0);
    }
    let x = track.center().x + new.clamp(-1.0, 1.0) * track.width() / 2.0;
    let p = ui.painter();
    p.rect_filled(track, 2.0, theme().line);
    let center = track.center().x;
    let filled = Rect::from_min_max(
        pos2(x.min(center), track.top()),
        pos2(x.max(center), track.bottom()),
    );
    p.rect_filled(filled, 2.0, theme().accent);
    let mark = Rect::from_center_size(track.center(), Vec2::new(2.0, 12.0));
    p.rect_filled(mark, 1.0, theme().muted);
    let active = response.hovered() || response.dragged() || response.has_focus();
    let radius = if active { 9.0 } else { 7.5 };
    p.circle_filled(pos2(x, track.center().y), radius, theme().text);
    focus_ring(ui, &response, rect, 6.0);
    response.widget_info(|| WidgetInfo::slider(true, f64::from(new), label));
    response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    (new != now).then_some(new)
}

fn crossfeed(ui: &mut Ui, e: &mut Equalizer) {
    ui.label(RichText::new("Crossfeed para fones").font(bold(16.0)));
    ui.horizontal_wrapped(|ui| {
        for choice in Crossfeed::ALL {
            let chosen = e.crossfeed == choice;
            let ink = if chosen { theme().text } else { theme().muted };
            let text = RichText::new(choice.name()).font(bold(14.0)).color(ink);
            if ui.selectable_label(chosen, text).clicked() {
                e.crossfeed = choice;
            }
        }
    });
    let text = "Passa um pouco de cada lado para o outro, como nas caixas de som, e cansa menos \
                o ouvido nos fones.";
    ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_naturally() {
        assert_eq!((hertz(31.0), hertz(16_000.0)), ("31".into(), "16k".into()));
        assert_eq!(decibels(0.0), "0");
        assert_eq!(decibels(6.0), "+6");
        assert_eq!(decibels(-2.5), "−2,5");
        assert_eq!(side(0.0), "No centro");
        assert_eq!(side(-0.3), "30% à esquerda");
        assert_eq!(decimal(-6.25, 1), "−6,2");
        assert_eq!(parse_decimal("−2,4 dB"), Some(-2.4));
        assert_eq!(parse_decimal("105 Hz"), Some(105.0));
    }

    #[test]
    fn a_profile_is_named_after_its_file() {
        let name = |p: &str| profile_name(Path::new(p));
        assert_eq!(
            name("C:/x/Sennheiser HD 600 ParametricEQ.txt"),
            "Sennheiser HD 600"
        );
        assert_eq!(name("meu fone.txt"), "meu fone");
        assert_eq!(name("ParametricEQ.txt"), "ParametricEQ");
    }
}
