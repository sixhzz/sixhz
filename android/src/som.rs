//! The "Som" sheet, with everything that shapes the sound: the equalizer with its bands or filters,
//! the curve that is moved with the finger, the presets, the crossfeed, the balance and the even
//! volume. And the "Saída" sheet, with where the sound goes and at what rate.

use crate::app::{App, Sheet};
use crate::bridge;
use crate::cast::Device;
use crate::crossfeed::Crossfeed;
use crate::effect::Effect;
use crate::eq::{
    self, BANDS, COUNT, Equalizer, FEELINGS, Kind, LIMIT, Mode, decibels, hertz, kind_name, side,
};
use crate::icons::{self, Icon};
use crate::limits;
use crate::loudness::Leveling;
use crate::outs::{self, Chosen, Rate};
use crate::pages::{keys, rows_from};
use crate::resample::Cut;
use crate::shape::Dither;
use crate::touch::{self, TOUCH, chip, choice, heading, icon_button, note, pill, row};
use crate::tuning::{self, Fader, Number, Plot, Typed};
use crate::usb;
use crate::widgets::*;
use eframe::egui::{self, Align2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};

/// What the "Som" sheet keeps while the app is open.
#[derive(Default)]
pub struct Som {
    /// Shows the controls that name what is heard instead of those of the mode.
    feel: bool,
    /// The filter that the controls under the curve change.
    chosen: usize,
    /// From the finger to the point it drags, so that the point does not jump.
    grip: Vec2,
    /// On the keypad, for the number it opened with.
    typed: Typed,
    /// The name of the preset being saved.
    name: String,
    /// The volume of a DAC, while the finger is on it.
    fader: Fader,
    /// What was wrong with the last profile.
    error: Option<String>,
    /// The output whose limit is open, and its name.
    limited: (Chosen, String),
}

impl App {
    /// Takes in the profile that the listener chose or pasted.
    pub fn follow_profile(&mut self) {
        let Some(profile) = bridge::take_profile() else {
            return;
        };
        match tuning::import(&profile.name, profile.text.as_deref()) {
            Ok(parametric) => {
                let mut e = self.settings.equalizer.clone();
                let name = parametric.name.clone();
                (e.on, e.mode, e.parametric) = (true, Mode::Parametric, parametric);
                self.som.chosen = 0;
                self.som.error = None;
                self.set_equalizer(e);
                self.notify(format!("“{name}” importado"));
            }
            Err(error) => self.som.error = Some(error),
        }
    }

    /// What becomes of the rate on the way, while something plays through Android.
    pub fn rate_text(&self) -> Option<String> {
        let path = self.player.path().filter(|p| !p.exclusive)?;
        let out = outs::real(&self.out.outs, bridge::routed());
        Some(outs::after(path.out_rate, self.out.mixer, out))
    }
}

pub fn sound(app: &mut App, ui: &mut Ui) {
    let mut e = app.settings.equalizer.clone();
    ui.horizontal(|ui| {
        touch::title(ui, "Som");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let text = if e.on {
                "Equalizador ligado"
            } else {
                "Equalizador desligado"
            };
            if chip(ui, text, e.on).clicked() {
                e.on = !e.on;
            }
        });
    });
    curve(app, ui, &mut e);
    egui::ScrollArea::vertical()
        .id_salt("sound")
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if chip(ui, "Sensação", app.som.feel).clicked() {
                    app.som.feel = true;
                }
                for (mode, name) in [
                    (Mode::Graphic, "Gráfico"),
                    (Mode::Parametric, "Paramétrico"),
                ] {
                    if chip(ui, name, e.mode == mode && !app.som.feel).clicked() {
                        (e.mode, app.som.feel) = (mode, false);
                    }
                }
            });
            match e.mode {
                _ if app.som.feel => feelings(ui, &mut e),
                Mode::Graphic => bands(app, ui, &mut e),
                Mode::Parametric => filters(app, ui, &mut e),
            }
            presets(app, ui, &mut e);
            heading(ui, "Slowed + reverb");
            effect(app, ui);
            heading(ui, "Balanço");
            balance(ui, &mut e);
            heading(ui, "Crossfeed para fones");
            ui.horizontal_wrapped(|ui| {
                for mode in Crossfeed::ALL {
                    if chip(ui, mode.name(), e.crossfeed == mode).clicked() {
                        e.crossfeed = mode;
                    }
                }
            });
            note(
                ui,
                "Passa um pouco de cada lado para o outro, como em caixas de som, e cansa menos o \
                 ouvido nos fones.",
            );
            heading(ui, "Compensação de loudness");
            loudness(app, ui);
            heading(ui, "Um equalizador para cada saída");
            own(app, ui);
            heading(ui, "Correção de sala");
            room(app, ui);
            heading(ui, "Volume igual");
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in Leveling::CHOICES {
                    if chip(ui, name, app.settings.leveling == mode).clicked() {
                        app.set_leveling(mode);
                    }
                }
            });
            note(
                ui,
                "Iguala o volume de faixa para faixa pelo ReplayGain. As músicas do celular sem \
                 ele são medidas uma vez, em segundo plano.",
            );
            heading(ui, "Saída");
            let rate = app.settings.rate.label(app.out.mixer);
            let place = app.output_name();
            let rate = format!("Taxa: {rate}");
            if choice(ui, Icon::Speaker, &place, &rate, false).clicked() {
                app.open(Sheet::Output);
            }
            if app.remote.on {
                note(
                    ui,
                    "O PC usa o equalizador dele: estes ajustes valem no celular.",
                );
            }
            ui.add_space(24.0);
        });
    if e != app.settings.equalizer {
        app.set_equalizer(e);
    }
}

/// The controls that name what is heard instead of a frequency.
fn feelings(ui: &mut Ui, e: &mut Equalizer) {
    ui.add_space(8.0);
    note(
        ui,
        "Diga o que falta no som em vez de mexer em frequências. Soma com o gráfico ou o \
         paramétrico, o que estiver em uso.",
    );
    for (i, feeling) in FEELINGS.iter().enumerate() {
        let width = ui.available_width();
        let label = format!("{}: de {} a {}", feeling.name, feeling.less, feeling.more);
        if let Some(part) = slide(ui, width, e.feel[i], &label.to_lowercase()) {
            let new = (part * 20.0).round() / 20.0;
            // Moving one means wanting to hear it.
            (e.feel[i], e.on) = (if new.abs() <= 0.05 { 0.0 } else { new }, true);
        }
        let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
        let p = ui.painter();
        let end = |at, align, text: &str| p.text(at, align, text, body(14.0), theme().muted);
        end(rect.left_center(), Align2::LEFT_CENTER, feeling.less);
        end(rect.right_center(), Align2::RIGHT_CENTER, feeling.more);
    }
    if e.feel.iter().any(|&part| part != 0.0) {
        ui.add_space(8.0);
        if chip(ui, "Zerar a sensação", false).clicked() {
            e.feel = Default::default();
        }
    }
    protection(ui, e);
}

/// The speed and the reverb.
fn effect(app: &mut App, ui: &mut Ui) {
    let before = app.settings.effect.sane();
    let mut new = before;
    ui.horizontal_wrapped(|ui| {
        for (effect, name) in Effect::PRESETS {
            if chip(ui, name, new == effect).clicked() {
                new = effect;
            }
        }
    });
    note(ui, "Velocidade:");
    ui.horizontal_wrapped(|ui| {
        for speed in [70, 75, 80, 85, 90, 95, 100, 105, 110, 120, 130] {
            if chip(ui, &format!("{speed}%"), new.speed == speed).clicked() {
                new.speed = speed;
            }
        }
    });
    note(ui, "Reverb:");
    ui.horizontal_wrapped(|ui| {
        for reverb in [0, 20, 40, 60, 80, 100] {
            let name = match reverb {
                0 => "Sem reverb".to_string(),
                some => format!("{some}%"),
            };
            if chip(ui, &name, new.reverb == reverb).clicked() {
                new.reverb = reverb;
            }
        }
    });
    if new != before {
        app.set_effect(new);
    }
    let playing = app.player.current().map(|e| vec![e.track.clone()]);
    if let Some(track) = playing.filter(|t| new.is_on() && crate::convert::fits(t))
        && pill(ui, "Salvar a música que toca assim", false).clicked()
    {
        app.open_converter(track);
        app.settings.convert.effect = new;
    }
    note(
        ui,
        "Mais lenta, a música fica também mais grave, como num disco; mais rápida, mais aguda. \
         Vale para todas as músicas até você voltar ao Normal. As caixas e TVs da rede tocam sem \
         este efeito.",
    );
}

/// More bass and treble at a low volume.
fn loudness(app: &mut App, ui: &mut Ui) {
    let mut new = app.settings.shaping.clone();
    ui.horizontal_wrapped(|ui| {
        for (on, name) in [(false, "Sem reforço"), (true, "Reforçar baixinho")] {
            if chip(ui, name, new.loudness.on == on).clicked() {
                new.loudness.on = on;
            }
        }
    });
    if new.loudness.on {
        note(ui, "Começa abaixo do volume:");
        ui.horizontal_wrapped(|ui| {
            for percent in [100, 90, 80, 70, 60, 50, 40] {
                if chip(ui, &format!("{percent}%"), new.loudness.from == percent).clicked() {
                    new.loudness.from = percent;
                }
            }
        });
    }
    note(
        ui,
        "Baixinho, o ouvido perde os graves e um pouco dos agudos. O reforço cresce conforme você \
         baixa o volume do celular, ou o do DAC direto, e some quando aumenta. Escolha o volume em \
         que a música já soa certa para você.",
    );
    if new != app.settings.shaping {
        app.set_shaping(new);
    }
}

/// Whether each output has an equalizer of its own.
fn own(app: &mut App, ui: &mut Ui) {
    let now = app.settings.own_equalizers;
    ui.horizontal_wrapped(|ui| {
        for (on, name) in [(false, "Um para tudo"), (true, "Um para cada saída")] {
            if chip(ui, name, now == on).clicked() && now != on {
                app.set_own_equalizers(on);
            }
        }
    });
    note(
        ui,
        "Troca o equalizador, o balanço e o crossfeed sozinho quando você conecta outro fone, caixa \
         ou DAC. Uma saída nova começa com o ajuste da anterior, e o que você mudar nela fica só \
         nela.",
    );
}

/// How the rate is changed and the bits are left out.
fn last_steps(app: &mut App, ui: &mut Ui) {
    let mut new = app.settings.shaping.clone();
    heading(ui, "Filtro de reamostragem");
    ui.horizontal_wrapped(|ui| {
        for (cut, name, _) in Cut::ALL {
            if chip(ui, name, new.cut == cut).clicked() {
                new.cut = cut;
            }
        }
    });
    let text = Cut::ALL[new.cut as usize].2;
    note(ui, &format!("{text}. Vale quando o sixhz converte a taxa."));
    heading(ui, "Dither");
    ui.horizontal_wrapped(|ui| {
        for (dither, name, _) in Dither::ALL {
            if chip(ui, name, new.dither == dither).clicked() {
                new.dither = dither;
            }
        }
    });
    let text = Dither::ALL[new.dither as usize].2;
    let text = format!(
        "{text}. Só entra quando o som perde bits, como de 24 para 16 num DAC direto. Pelo Android \
         o som vai inteiro e não precisa dele."
    );
    note(ui, &text);
    if new != app.settings.shaping {
        app.set_shaping(new);
    }
}

/// The impulse file that corrects the headphones or the speakers.
fn room(app: &mut App, ui: &mut Ui) {
    let saved = app.settings.room.clone();
    if !saved.name.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (on, name) in [(false, "Desligada"), (true, "Ligada")] {
                if chip(ui, name, saved.on == on).clicked() {
                    app.set_room_on(on);
                }
            }
        });
        let about = app.impulse().map(crate::room::Impulse::describe);
        let about = about.map_or_else(|| saved.name.clone(), |a| format!("{}: {a}", saved.name));
        note(ui, &about);
        ui.add_space(6.0);
    }
    ui.horizontal_wrapped(|ui| {
        if chip(ui, "Escolher o arquivo de impulso", false).clicked() {
            crate::bridge::choose_file();
        }
        if !saved.name.is_empty() && chip(ui, "Remover", false).clicked() {
            app.remove_room();
        }
    });
    note(
        ui,
        "Um filtro de convolução (arquivo WAV de impulso, como os do REW) corrige o som dos \
         seus fones ou das caixas. O volume baixa o necessário para o som não distorcer.",
    );
}

/// The curve of all that acts, with a point for each band or filter to move with the finger.
fn curve(app: &mut App, ui: &mut Ui, e: &mut Equalizer) {
    let height = (ui.available_height() * 0.3).clamp(130.0, 210.0);
    let size = vec2(ui.available_width(), height);
    let (panel, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(panel, 12.0, theme().surface);
    let plot = Plot(Rect::from_min_max(
        panel.min + vec2(34.0, 14.0),
        panel.max - vec2(16.0, 24.0),
    ));
    grid(ui, plot);
    let acting = tuning::acting(e);
    let sum = |hz: f64| acting.decibels_at(hz) + e.feeling_at(hz);
    let at = |hz: f32| plot.at(hz, sum(f64::from(hz)) as f32);
    let points: Vec<_> = (0..=120)
        .map(|i| at(20.0 * 1000f32.powf(i as f32 / 120.0)))
        .collect();
    let ink = if e.on { theme().accent } else { theme().muted };
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(2.5, ink)));
    let filters = if app.som.feel {
        Vec::new()
    } else {
        acting.filters
    };
    let parametric = e.mode == Mode::Parametric;
    let last = filters.len().saturating_sub(1);
    app.som.chosen = app.som.chosen.min(last);
    // The chosen one last, so that it is on top of the others, also for the finger.
    let chosen = app.som.chosen;
    let order = (0..filters.len()).filter(|&i| i != chosen);
    for i in order.chain((chosen < filters.len()).then_some(chosen)) {
        let f = filters[i];
        let spot = plot.at(f.hz, f.gain);
        // The bands are closer together than a finger is wide: each gets its share.
        let reach = if parametric {
            TOUCH
        } else {
            plot.0.width() / 9.0
        };
        let grab = Rect::from_center_size(spot, vec2(reach, TOUCH)).intersect(panel);
        let id = egui::Id::unique(("eq-point", parametric, i));
        let response = ui.interact(grab, id, Sense::click_and_drag());
        if let Some(finger) = response.interact_pointer_pos() {
            if response.drag_started() || response.clicked() {
                // A drag is known only once the finger has moved a little.
                let pressed = ui.input(|i| i.pointer.press_origin());
                app.som.grip = spot - pressed.unwrap_or(finger);
                app.som.chosen = i;
            }
            if response.dragged() {
                let (hz, db) = plot.value(finger + app.som.grip);
                if parametric {
                    Number::Hertz(i).write(e, hz);
                    Number::Gain(i).write(e, db);
                } else {
                    Number::Band(i).write(e, (db * 2.0).round() / 2.0);
                }
            }
        }
        let held = parametric && i == app.som.chosen;
        let fill = match (f.on, held) {
            (false, _) => theme().surface,
            (true, true) => theme().accent,
            (true, false) => theme().text,
        };
        let p = ui.painter();
        let radius = if held { 11.0 } else { 7.0 };
        p.circle(spot, radius, fill, Stroke::new(1.5, theme().text));
        if held {
            let ink = if f.on {
                theme().on_accent
            } else {
                theme().text
            };
            let number = (i + 1).to_string();
            p.text(spot, Align2::CENTER_CENTER, number, bold(12.0), ink);
        }
    }
}

fn grid(ui: &Ui, plot: Plot) {
    let p = ui.painter();
    let small = body(11.5);
    for db in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        let ink = if db == 0.0 {
            theme().muted
        } else {
            theme().line
        };
        p.hline(plot.0.x_range(), plot.y(db), Stroke::new(1.0, ink));
        let at = pos2(plot.0.left() - 6.0, plot.y(db));
        let text = decibels(db);
        p.text(at, Align2::RIGHT_CENTER, text, small.clone(), theme().muted);
    }
    for hz in [20.0, 100.0, 1000.0, 10_000.0, 20_000.0] {
        let x = plot.x(hz);
        p.vline(x, plot.0.y_range(), Stroke::new(1.0, theme().line));
        // The last one has room only to its left.
        let (x, align) = if hz == 20_000.0 {
            (x + 12.0, Align2::RIGHT_TOP)
        } else {
            (x, Align2::CENTER_TOP)
        };
        let at = pos2(x, plot.0.bottom() + 5.0);
        p.text(at, align, hertz(hz), small.clone(), theme().muted);
    }
}

fn bands(app: &mut App, ui: &mut Ui, e: &mut Equalizer) {
    ui.horizontal_wrapped(|ui| {
        for (name, bands) in eq::PRESETS {
            if chip(ui, name, e.on && e.bands == bands).clicked() {
                (e.on, e.bands) = (true, bands);
            }
        }
    });
    ui.add_space(6.0);
    for (k, hz) in BANDS.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let name = if *hz >= 1000.0 {
                format!("{} kHz", hz / 1000.0)
            } else {
                format!("{hz} Hz")
            };
            let (label, _) = ui.allocate_exact_size(vec2(58.0, TOUCH), Sense::hover());
            let at = label.left_center();
            (ui.painter()).text(at, Align2::LEFT_CENTER, &name, body(14.5), theme().muted);
            let width = ui.available_width() - 72.0;
            let label = format!("Banda de {name}");
            if let Some(part) = slide(ui, width, e.bands[k] / LIMIT, &label) {
                // Half a decibel at a time, and zero is easy to hit.
                let db = (part * LIMIT * 2.0).round() / 2.0;
                let db = if db.abs() <= 0.5 { 0.0 } else { db };
                Number::Band(k).write(e, db);
            }
            value(app, ui, e, Number::Band(k), 68.0);
        });
    }
    protection(ui, e);
}

/// A slider from -1 to 1 with its zero in the middle. Gives where the finger puts it.
fn slide(ui: &mut Ui, width: f32, at: f32, label: &str) -> Option<f32> {
    let size = vec2(width.max(80.0), TOUCH);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 22.0, 4.0));
    let (middle, half) = (track.center().x, track.width() / 2.0);
    let moved = response.dragged() || response.clicked();
    let new = (response.interact_pointer_pos().filter(|_| moved))
        .map(|p| ((p.x - middle) / half).clamp(-1.0, 1.0));
    let x = middle + new.unwrap_or(at).clamp(-1.0, 1.0) * half;
    let p = ui.painter();
    p.rect_filled(track, 2.0, theme().line);
    let filled = Rect::from_min_max(
        pos2(x.min(middle), track.top()),
        pos2(x.max(middle), track.bottom()),
    );
    p.rect_filled(filled, 2.0, theme().accent);
    let mark = Rect::from_center_size(track.center(), vec2(2.0, 12.0));
    p.rect_filled(mark, 1.0, theme().muted);
    p.circle_filled(pos2(x, track.center().y), 10.0, theme().text);
    response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(at), label));
    new
}

/// A number in a box: tapped, the keypad changes it.
fn value(app: &mut App, ui: &mut Ui, e: &Equalizer, number: Number, width: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, TOUCH), Sense::click());
    let inside = Rect::from_center_size(rect.center(), vec2(width, 36.0));
    ui.painter().rect_filled(inside, 8.0, theme().surface);
    let text = number.text(number.read(e));
    touch::centered(ui, rect, &text, 14.5, theme().text);
    let label = format!("{}: {text}", number.name());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    if response.clicked() {
        app.som.typed = Typed::default();
        app.open(Sheet::Number(number));
    }
}

/// The number between "−" and "+", with its name at the left.
fn stepper(app: &mut App, ui: &mut Ui, e: &mut Equalizer, number: Number) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let width = (ui.available_width() - 2.0 * TOUCH - 90.0 - 6.0).max(40.0);
        let (label, _) = ui.allocate_exact_size(vec2(width, TOUCH), Sense::hover());
        let at = label.left_center() - vec2(0.0, 10.0);
        let name = number.name();
        line(ui.painter(), at, width, name, body(15.0), theme().text);
        let less = format!("Diminuir: {name}");
        if icon_button(ui, Icon::Minus, 16.0, theme().text, &less).clicked() {
            number.step(e, false);
        }
        value(app, ui, e, number, 90.0);
        let more = format!("Aumentar: {name}");
        if icon_button(ui, Icon::Plus, 16.0, theme().text, &more).clicked() {
            number.step(e, true);
        }
    });
}

fn filters(app: &mut App, ui: &mut Ui, e: &mut Equalizer) {
    if !e.parametric.name.is_empty() {
        note(ui, &format!("Perfil: {}", e.parametric.name));
    }
    ui.horizontal_wrapped(|ui| {
        for (i, f) in e.parametric.filters.iter().enumerate() {
            let off = if f.on { "" } else { " (desligado)" };
            let text = format!("{} · {:.0} Hz{off}", i + 1, f.hz);
            if chip(ui, &text, i == app.som.chosen).clicked() {
                app.som.chosen = i;
            }
        }
        if e.parametric.filters.len() < COUNT && chip(ui, "+ Filtro", false).clicked() {
            app.som.chosen = tuning::add(e).unwrap_or(0);
        }
    });
    let i = app.som.chosen;
    if let Some(f) = e.parametric.filters.get(i).copied() {
        ui.horizontal_wrapped(|ui| {
            for kind in [Kind::Peak, Kind::LowShelf, Kind::HighShelf] {
                if chip(ui, kind_name(kind), f.kind == kind).clicked() {
                    e.parametric.filters[i].kind = kind;
                }
            }
        });
        for number in [Number::Hertz(i), Number::Gain(i), Number::Width(i)] {
            stepper(app, ui, e, number);
        }
        ui.horizontal_wrapped(|ui| {
            let text = if f.on {
                "Desligar filtro"
            } else {
                "Ligar filtro"
            };
            if chip(ui, text, false).clicked() {
                e.parametric.filters[i].on = !f.on;
            }
            if chip(ui, "Remover", false).clicked() {
                app.som.chosen = tuning::remove(&mut e.parametric, i).unwrap_or(0);
            }
        });
    } else {
        note(
            ui,
            "Nenhum filtro ainda. Adicione um e mova o ponto na curva com o dedo, ou importe o \
             perfil do seu fone.",
        );
    }
    heading(ui, "Pré-amplificação");
    stepper(app, ui, e, Number::Preamp);
    protection(ui, e);
    heading(ui, "Perfil de fone (AutoEQ)");
    let gap = 10.0;
    let width = ((ui.available_width() - gap) / 2.0).min(220.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        if touch::wide(ui, Icon::Folder, "Arquivo", false, width).clicked() {
            app.som.error = None;
            bridge::choose_profile();
        }
        if touch::wide(ui, Icon::Paste, "Colar", false, width).clicked() {
            app.som.error = None;
            bridge::paste_profile();
        }
    });
    if let Some(error) = &app.som.error {
        warning(ui, error);
    }
    note(
        ui,
        "Baixe o arquivo ParametricEQ.txt do seu fone no AutoEQ e escolha aqui, ou copie o texto \
         dele e toque em Colar.",
    );
}

fn protection(ui: &mut Ui, e: &Equalizer) {
    let db = tuning::protection(e);
    let text = if e.on && db >= 0.05 {
        format!(
            "Proteção contra distorção: o volume geral baixa {} dB para o que foi aumentado caber.",
            eq::decimal(db.into(), 1)
        )
    } else {
        "Se a soma passar do limite, o volume geral baixa o necessário para não distorcer.".into()
    };
    note(ui, &text);
}

fn presets(app: &mut App, ui: &mut Ui, e: &mut Equalizer) {
    heading(ui, "Minhas predefinições");
    let mut gone = None;
    for (i, preset) in app.settings.presets.iter().enumerate() {
        let what = match preset.mode {
            Mode::Graphic => "Gráfico".to_string(),
            Mode::Parametric => {
                let filters = count(preset.parametric.filters.len(), "filtro", "filtros");
                format!("Paramétrico, {filters}")
            }
        };
        let (rect, response) = row(ui, 56.0);
        let chosen = e.on && preset.is(e);
        let ink = if chosen { theme().accent } else { theme().text };
        let text = Rect::from_min_max(rect.min + vec2(6.0, 0.0), rect.max - vec2(TOUCH, 0.0));
        touch::two_lines(ui, text, &preset.name, &what, ink);
        let close = pos2(rect.right() - TOUCH / 2.0, rect.center().y);
        let place = Rect::from_center_size(close, Vec2::splat(TOUCH));
        let remove = ui.interact(place, egui::Id::unique(("preset", i)), Sense::click());
        icons::paint(ui.painter(), close, 14.0, Icon::Close, theme().muted);
        let label = format!("Excluir “{}”", preset.name);
        remove.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        if remove.clicked() {
            gone = Some(i);
        } else if response.clicked() {
            preset.apply(e);
            app.som.chosen = 0;
        }
    }
    if let Some(i) = gone {
        let preset = app.settings.presets.remove(i);
        app.notify(format!("“{}” excluída", preset.name));
        app.changed();
    }
    if pill(ui, "Salvar com um nome", false).clicked() {
        app.som.name = match e.mode {
            Mode::Parametric => e.parametric.name.clone(),
            Mode::Graphic => String::new(),
        };
        app.open(Sheet::Name);
    }
}

fn balance(ui: &mut Ui, e: &mut Equalizer) {
    let width = ui.available_width();
    if let Some(part) = slide(ui, width, e.balance, "Balanço") {
        let new = (part * 20.0).round() / 20.0;
        e.balance = if new.abs() <= 0.05 { 0.0 } else { new };
    }
    let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    let p = ui.painter();
    let end = |at, align, text: &str| p.text(at, align, text, body(14.0), theme().muted);
    end(rect.left_center(), Align2::LEFT_CENTER, "Esquerda");
    end(rect.right_center(), Align2::RIGHT_CENTER, "Direita");
    touch::centered(ui, rect, &side(e.balance), 14.5, theme().text);
}

/// The keypad for one number of the equalizer.
pub fn number(app: &mut App, ui: &mut Ui, number: Number) {
    let mut e = app.settings.equalizer.clone();
    touch::title(ui, number.name());
    let (low, high) = number.range().into_inner();
    note(
        ui,
        &format!("De {} a {}", number.text(low), number.text(high)),
    );
    ui.add_space(8.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
    ui.painter().rect_filled(rect, 10.0, theme().surface);
    let typed = app.som.typed.0.clone();
    let (text, ink) = if typed.is_empty() {
        (number.text(number.read(&e)), theme().muted)
    } else {
        (format!("{typed} {}", number.unit()), theme().text)
    };
    let center = rect.center();
    (ui.painter()).text(center, Align2::CENTER_CENTER, text, bold(26.0), ink);
    ui.add_space(8.0);
    let last: &[&str] = if number.can_be_negative() {
        &["±", "0", ",", "⌫"]
    } else {
        &["0", ",", "⌫"]
    };
    if let Some(key) = keys(ui, last) {
        app.som.typed.key(key);
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        if pill(ui, "Pronto", true).clicked() {
            if let Some(value) = app.som.typed.value() {
                number.write(&mut e, value);
            }
            app.close();
        }
        if number.can_be_negative() && pill(ui, "Zerar", false).clicked() {
            number.write(&mut e, 0.0);
            app.close();
        }
    });
    if e != app.settings.equalizer {
        app.set_equalizer(e);
    }
}

/// The name for the preset, typed on the keyboard of the system.
pub fn name(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Salvar predefinição");
    ui.add_space(8.0);
    let field = egui::TextEdit::singleline(&mut app.som.name)
        .hint_text("Nome, como “Carro”")
        .char_limit(40)
        .font(body(18.0))
        .margin(vec2(14.0, 12.0))
        .desired_width(f32::INFINITY);
    let response = ui.add(field);
    if app.fresh {
        response.request_focus();
        bridge::keyboard(true);
    } else if response.gained_focus() {
        bridge::keyboard(true);
    }
    let entered = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.add_space(10.0);
    if pill(ui, "Salvar", true).clicked() || entered {
        let (name, e) = (app.som.name.clone(), app.settings.equalizer.clone());
        if tuning::keep(&mut app.settings.presets, &name, &e) {
            app.changed();
            app.close();
            app.notify(format!("“{}” salva", name.trim()));
        }
    }
    ui.add_space(8.0);
    note(
        ui,
        "Guarda as bandas ou os filtros de agora. Um nome que já existe é substituído.",
    );
}

/// The volume of the DAC that plays without Android, or of the device of the network that plays:
/// the phone's own does not change it.
pub fn dac_volume(app: &mut App, ui: &mut Ui) {
    let away = app.player.casting().is_some();
    let now = match away {
        true => app.player.volume(),
        false => usb::volume(),
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (spot, _) = ui.allocate_exact_size(vec2(32.0, TOUCH), Sense::hover());
        icons::paint(
            ui.painter(),
            spot.center(),
            20.0,
            Icon::Volume,
            theme().muted,
        );
        let size = vec2(ui.available_width() - 48.0, TOUCH);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 20.0, 4.0));
        let part = |x: f32| (x - track.left()) / track.width();
        let mut new = now;
        if let Some(p) = response.interact_pointer_pos() {
            if response.drag_started() {
                let pressed = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
                app.som.fader.release();
                new = app.som.fader.drag(now, part(pressed.x));
            }
            if response.dragged() {
                new = app.som.fader.drag(now, part(p.x));
                if app.som.fader.held_back(part(p.x)) {
                    app.notify("Para passar de 60%, solte e arraste de novo.");
                }
            } else if response.clicked() {
                new = Fader::tap(now, part(p.x));
            }
            let most = match away {
                true => 1.0,
                false => limits::of(&app.chosen_output()),
            };
            if new > most {
                new = most;
                app.notify(format!(
                    "O volume máximo desta saída é {:.0}%.",
                    most * 100.0
                ));
            }
        }
        if response.drag_stopped() {
            app.som.fader.release();
        }
        if new != now && away {
            app.player.set_speaker_volume(new);
        } else if new != now {
            usb::set_volume(new);
            // The number is right here: it does not need to be said as well.
            let _ = usb::take_note();
        }
        let x = track.left() + track.width() * new;
        let p = ui.painter();
        p.rect_filled(track, 2.0, theme().line);
        let filled = Rect::from_min_max(track.min, pos2(x, track.bottom()));
        p.rect_filled(filled, 2.0, theme().accent);
        p.circle_filled(pos2(x, track.center().y), 9.0, theme().text);
        let percent = format!("{:.0}%", new * 100.0);
        let at = pos2(rect.right() + 46.0, rect.center().y);
        p.text(at, Align2::RIGHT_CENTER, percent, body(14.0), theme().muted);
        let name = match away {
            true => "Volume do aparelho",
            false => "Volume do DAC",
        };
        response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(new * 100.0), name));
    });
}

/// Where the sound goes, and the rate it is handed over at.
pub fn output(app: &mut App, ui: &mut Ui) {
    touch::title(ui, "Saída");
    rows_from(ui, "output", None).show(ui, |ui| {
        places(app, ui);
        if app.remote.on {
            note(
                ui,
                "O som sai no PC, na saída e na taxa escolhidas no sixhz de lá. Escolha uma saída \
                 do celular para trazer a música de volta.",
            );
        } else if app.player.casting().is_some() {
            note(
                ui,
                "O aparelho toca do jeito dele: o equalizador, o limite de volume e o DAC direto \
                 não valem lá. Os botões de volume do celular mudam o volume dele. Escolha uma \
                 saída do celular para trazer a música de volta.",
            );
        } else {
            limits_of_outputs(app, ui);
            if !app.settings.basic {
                rates(app, ui);
                last_steps(app, ui);
                dsd(app, ui);
            }
        }
        ui.add_space(24.0);
    });
}

/// The outputs that are there, each with the most its volume may be.
fn limits_of_outputs(app: &mut App, ui: &mut Ui) {
    heading(ui, "Volume máximo");
    let dacs = app.out.dacs.iter().filter(|_| !app.settings.basic);
    let all: Vec<(Chosen, String)> = (app.out.outs.iter())
        .map(|o| (o.chosen(), o.label()))
        .chain(dacs.map(|d| (Chosen::dac(&d.id), format!("{} (direto)", d.name))))
        .collect();
    for (output, name) in all {
        let percent = app.settings.limits.get(&output.key());
        let about = limits::label(percent.copied().unwrap_or(100));
        let label = format!("Limite: {name}");
        if choice(ui, Icon::Volume, &label, &about, false).clicked() {
            app.som.limited = (output, name);
            app.open(Sheet::Limit);
        }
    }
    note(
        ui,
        "Protege o ouvido: enquanto o sixhz toca, o volume não passa do limite da saída, nem \
         pelos botões do celular.",
    );
}

/// The most the volume may be on one output.
pub fn limit(app: &mut App, ui: &mut Ui) {
    let (output, name) = app.som.limited.clone();
    touch::title(ui, "Volume máximo");
    note(ui, &name);
    ui.add_space(8.0);
    let now = app.settings.limits.get(&output.key()).copied();
    let now = now.unwrap_or(100);
    ui.horizontal_wrapped(|ui| {
        for percent in limits::CHOICES {
            if chip(ui, &limits::label(percent), percent == now).clicked() {
                app.set_limit(&output, percent);
            }
        }
    });
    ui.add_space(8.0);
    let text = if output.direct().is_some() {
        "É o volume do sixhz neste DAC. O começo baixo com um DAC novo e a parada em 60% ao \
         arrastar continuam valendo."
    } else {
        "É uma parte do volume de mídia do Android, que anda em degraus: o sixhz para no degrau \
         logo abaixo. Vale só enquanto ele toca, e os outros apps não são limitados."
    };
    note(ui, text);
}

/// The Chromecast, DLNA and AirPlay devices, looked for while the sheet is open.
fn devices(app: &mut App, ui: &mut Ui, playing_on: Option<&Device>) {
    app.speakers.look(ui.ctx(), false);
    heading(ui, "Aparelhos na rede");
    let mut found = app.speakers.devices();
    if let Some(d) = playing_on
        && !found.iter().any(|f| f.id == d.id)
    {
        found.insert(0, d.clone());
    }
    let searching = app.speakers.searching();
    if found.is_empty() {
        let text = match searching {
            true => "Procurando Chromecast, DLNA e AirPlay…",
            false => {
                "Nenhum Chromecast, DLNA ou AirPlay encontrado. O aparelho e o celular precisam \
                 estar no mesmo Wi-Fi. Os que só têm AirPlay 2, como HomePod e Apple TV, ainda \
                 não tocam."
            }
        };
        note(ui, text);
    }
    for d in found {
        let on = playing_on.is_some_and(|p| p.id == d.id);
        if choice(ui, Icon::Speaker, &d.name, &d.about(), on).clicked() && !on {
            app.cast_to(d, ui.ctx());
        }
    }
}

fn places(app: &mut App, ui: &mut Ui) {
    let chosen = app.chosen_output();
    let cast = app.player.casting();
    let real = outs::real(&app.out.outs, bridge::routed()).cloned();
    let dacs = match app.settings.basic {
        true => &[][..],
        false => &app.out.dacs,
    };
    for l in outs::lines(&app.out.outs, dacs, &chosen) {
        let here = !app.remote.on && cast.is_none() && outs::same(&l.chosen, &chosen);
        let icon = match l.chosen.kind.as_str() {
            "" => Icon::Phone,
            "bluetooth" => Icon::Bluetooth,
            "wired" => Icon::Headphones,
            "usb" | "direct" => Icon::Usb,
            _ => Icon::Speaker,
        };
        let about = match &real {
            Some(out) if here && l.chosen.is_automatic() => format!("Agora: {}", out.label()),
            _ if l.chosen.direct().is_some_and(|id| !usb::allowed(id)) => {
                "Toque e deixe o sixhz usar o DAC".into()
            }
            _ => l.about.clone(),
        };
        if choice(ui, icon, &l.name, &about, here).clicked() {
            match l.chosen.direct().filter(|id| here && !usb::allowed(id)) {
                // The listener said no before, and now taps again.
                Some(id) => usb::ask(id),
                None if here => {}
                None => app.choose_output(l.chosen),
            }
        }
    }
    if app.settings.pc.is_some() {
        let about = if app.remote.moving() {
            "Passando a música…"
        } else {
            "Ele toca a fila, e o celular controla"
        };
        let name = app.pc_name();
        if choice(ui, Icon::Pc, &name, about, app.remote.on).clicked() {
            app.hand_over();
        }
    } else {
        note(ui, "Para tocar também no PC, conecte-o em “No PC”.");
    }
    if !app.settings.basic {
        devices(app, ui, cast.as_ref());
    }
    if app.remote.on || cast.is_some() {
        return;
    }
    let path = app.player.path();
    if chosen.direct().is_some_and(|id| !usb::allowed(id)) {
        if chosen.engine_id(&app.out.outs, &app.out.dacs).is_some() {
            warning(
                ui,
                "Falta a permissão para usar o DAC: até lá o som sai pelo Android.",
            );
        }
    } else if let Some(why) = path.as_ref().and_then(|p| p.fallback.as_ref()) {
        let text = format!(
            "O Android não aceitou tocar nesta saída, e o som foi para onde ele manda. ({why})"
        );
        warning(ui, &text);
    } else if let Some(out) = real
        && !chosen.is_automatic()
        && chosen.direct().is_none()
        && chosen.find(&app.out.outs) != Some(&out)
    {
        let text = format!("O Android está mandando o som para: {}.", out.label());
        warning(ui, &text);
    }
}

fn warning(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).color(theme().accent).size(15.0);
    ui.add(egui::Label::new(text).wrap());
}

/// How files in DSD reach the DAC.
fn dsd(app: &mut App, ui: &mut Ui) {
    use crate::dsd::Way;
    heading(ui, "Arquivos DSD");
    let (now, level) = (app.settings.dsd, !app.settings.dsd_quiet);
    ui.horizontal_wrapped(|ui| {
        for (way, name) in Way::ALL {
            if chip(ui, name, way == now).clicked() {
                app.set_dsd(way, level);
            }
        }
    });
    let text = match now {
        Way::Pcm => "Os arquivos DSF e DFF viram PCM no sixhz e tocam em qualquer saída.",
        _ => {
            "O DSD vai sem mudança para o DAC, só na saída direta. Não dá para mudar o volume de \
             um DSD: ele só sai assim com o volume em 100% e sem equalizador, volume igual, \
             crossfade nem correção de sala. Fora disso, ou se o DAC não aceitar, vira PCM e as \
             proteções de volume continuam valendo."
        }
    };
    note(ui, text);
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        for (on, name) in [(true, "Igualar o volume"), (false, "Volume original")] {
            if chip(ui, name, level == on).clicked() {
                app.set_dsd(now, on);
            }
        }
    });
    note(
        ui,
        "O DSD é gravado mais baixo. Igualar sobe até 6 dB quando ele vira PCM, para ficar como as \
         outras músicas.",
    );
}

fn rates(app: &mut App, ui: &mut Ui) {
    heading(ui, "Taxa de saída");
    let direct = app.settings.output.direct().map(usb::rates);
    let now = app.settings.rate;
    let mixer = app.out.mixer;
    let mut choices = outs::rates(direct.as_deref());
    // Chosen for another output, it is still what counts.
    if !choices.contains(&now) && !matches!(now, Rate::Up(_)) {
        choices.push(now);
    }
    ui.horizontal_wrapped(|ui| {
        for rate in choices {
            if chip(ui, &rate.label(mixer), rate == now).clicked() {
                app.set_rate(rate);
            }
        }
    });
    let text = match (now, direct.is_some(), mixer) {
        (Rate::Android, true, _) => "Direto no DAC não há mixer: cada música sai na própria taxa.",
        (Rate::Android, false, None) => {
            "O Android não informou a taxa dele: cada música sai na própria taxa."
        }
        (Rate::Android, ..) => {
            "O sixhz reamostra com mais cuidado do que o Android e entrega na taxa dele."
        }
        (Rate::Fixed(_), ..) => "As músicas em outra taxa são reamostradas pelo sixhz.",
        (Rate::Auto, ..) => "Cada música sai do sixhz na taxa do arquivo.",
        (Rate::Up(_), true, _) => "Cada música sai na própria taxa dobrada, como escolhido abaixo.",
        (Rate::Up(_), false, _) => {
            "O upsampling escolhido abaixo só vale direto no DAC. Pelo Android, cada música sai na \
             própria taxa."
        }
    };
    note(ui, text);
    if direct.is_some_and(|rates| rates.is_empty()) {
        ui.add_space(6.0);
        note(
            ui,
            "As taxas que este DAC aceita aparecem aqui depois que ele tocar uma vez.",
        );
    }
    if let Some(text) = app.rate_text() {
        ui.add_space(6.0);
        note(ui, &text);
    }
    heading(ui, "Upsampling");
    ui.horizontal_wrapped(|ui| {
        let none = !matches!(now, Rate::Up(_));
        if chip(ui, "Sem upsampling", none).clicked() && !none {
            app.set_rate(Rate::Auto);
        }
        for most in crate::output::UPS {
            let name = format!("Até {} kHz", crate::output::khz(most));
            if chip(ui, &name, now == Rate::Up(most)).clicked() {
                app.set_rate(Rate::Up(most));
            }
        }
    });
    note(
        ui,
        "Direto no DAC, dobra a taxa de cada música até onde você deixar e o DAC aceitar: 44,1 \
         vira 88,2, 176,4 ou 352,8. O som deixa de ser bit-perfect e não ganha detalhe que não \
         estava no arquivo, e gasta um pouco mais de bateria.",
    );
}
