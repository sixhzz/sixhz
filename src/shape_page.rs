//! The choices of `shape.rs`: the filter and the dither on the settings page, the loudness, the
//! equalizer of each output and the speakers on that of the equalizer. Only in the advanced mode.

use crate::app::App;
use crate::effect::{self, Effect};
use crate::pages::chip;
use crate::resample::Cut;
use crate::shape::{Dither, Shaping};
use crate::speakers::{self, CM_PER_MS, Speakers};
use crate::widgets::*;
use eframe::egui::{Label, RichText, Slider, Ui};

/// The volumes offered as the one where the music sounds right.
const FROM: [u8; 7] = [100, 90, 80, 70, 60, 50, 40];

fn about(ui: &mut Ui, text: &str) {
    ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
}

impl App {
    fn shape(&mut self, new: Shaping) {
        if new != self.settings.shaping {
            self.set_shaping(new);
        }
    }

    pub fn filter_choice(&mut self, ui: &mut Ui) {
        let mut new = self.settings.shaping.clone();
        topic(ui, "Filtro de reamostragem");
        ui.horizontal_wrapped(|ui| {
            for (cut, name, _) in Cut::ALL {
                if chip(ui, new.cut == cut, name).clicked() {
                    new.cut = cut;
                }
            }
        });
        let text = Cut::ALL[new.cut as usize].2;
        about(
            ui,
            &format!(
                "{text}. Vale quando o sixhz converte a taxa no modo exclusivo. Fora dele, quem converte é o Windows."
            ),
        );
        topic(ui, "Dither");
        ui.horizontal_wrapped(|ui| {
            for (dither, name, _) in Dither::ALL {
                if chip(ui, new.dither == dither, name).clicked() {
                    new.dither = dither;
                }
            }
        });
        let text = Dither::ALL[new.dither as usize].2;
        about(
            ui,
            &format!(
                "{text}. Só entra quando o som perde bits, como de 24 para 16. Um arquivo sem mudança continua bit-perfect."
            ),
        );
        self.shape(new);
    }

    /// "Slowed + reverb" and what is like it.
    pub fn effect_part(&mut self, ui: &mut Ui) {
        let mut new = self.settings.effect.sane();
        ui.label(RichText::new("Slowed + reverb").font(bold(16.0)));
        ui.horizontal_wrapped(|ui| {
            for (effect, name) in Effect::PRESETS {
                if chip(ui, new == effect, name).clicked() {
                    new = effect;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Velocidade");
            let slider = Slider::new(&mut new.speed, effect::SPEEDS).suffix("%");
            name_slider(&ui.add(slider), "Velocidade", f64::from(new.speed));
            ui.label("Reverb");
            let slider = Slider::new(&mut new.reverb, 0..=100).suffix("%");
            name_slider(&ui.add(slider), "Reverb", f64::from(new.reverb));
        });
        if new != self.settings.effect {
            self.settings.effect = new;
            self.changed();
        }
        let playing = self.player.current().map(|e| vec![e.track.clone()]);
        if let Some(track) = playing.filter(|t| new.is_on() && crate::convert::fits(t))
            && secondary_button(ui, icon::DOWNLOAD, "Salvar a música que toca assim").clicked()
        {
            self.open_converter(track);
            self.settings.convert.effect = new;
        }
        about(
            ui,
            "Mais lenta, a música fica também mais grave, como num disco; mais rápida, mais aguda. \
             Vale para todas as músicas até você voltar ao Normal. As caixas e TVs da rede tocam \
             sem este efeito.",
        );
    }

    pub fn loudness_part(&mut self, ui: &mut Ui) {
        let mut new = self.settings.shaping.clone();
        ui.label(RichText::new("Compensação de loudness").font(bold(16.0)));
        ui.checkbox(
            &mut new.loudness.on,
            "Reforçar graves e agudos em volume baixo",
        );
        if new.loudness.on {
            ui.horizontal_wrapped(|ui| {
                ui.label("Começa abaixo do volume");
                for percent in FROM {
                    let chosen = new.loudness.from == percent;
                    if chip(ui, chosen, &format!("{percent}%")).clicked() {
                        new.loudness.from = percent;
                    }
                }
            });
        }
        about(
            ui,
            "Baixinho, o ouvido perde os graves e um pouco dos agudos. O reforço cresce conforme \
             você baixa o volume do sixhz e some quando aumenta. Escolha o volume em que a música \
             já soa certa para você. O volume do Windows não conta.",
        );
        self.shape(new);
    }

    pub fn own_equalizer_part(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Um equalizador para cada saída").font(bold(16.0)));
        let mut own = self.settings.own_equalizers;
        if (ui.checkbox(
            &mut own,
            "Trocar sozinho quando eu mudar de fone, caixa ou DAC",
        ))
        .clicked()
        {
            self.set_own_equalizers(own);
        }
        let id = self.output_id().filter(|_| own).cloned();
        if let Some(d) = id.and_then(|id| self.devices.iter().find(|d| d.id == id)) {
            ui.label(format!("Agora você está ajustando: {}", d.name));
        }
        about(
            ui,
            "Cada saída guarda o seu equalizador, o balanço e o crossfeed. Uma saída nova começa \
             com o ajuste da anterior, e o que você mudar nela fica só nela.",
        );
    }

    pub fn speakers_part(&mut self, ui: &mut Ui) {
        let mut new = self.settings.shaping.clone();
        let s = &mut new.speakers;
        ui.label(RichText::new("Caixas de som").font(bold(16.0)));
        ui.checkbox(&mut s.sub, "Mandar os graves para um subwoofer");
        if s.sub {
            ui.horizontal(|ui| {
                ui.label("Corte");
                let range = speakers::HERTZ;
                let slider = Slider::new(&mut s.hz, range).step_by(5.0).suffix(" Hz");
                name_slider(&ui.add(slider), "Corte do subwoofer", f64::from(s.hz));
                ui.label("Nível");
                let slider = with_comma(Slider::new(&mut s.level, speakers::LEVEL))
                    .step_by(0.5)
                    .suffix(" dB");
                name_slider(&ui.add(slider), "Nível do subwoofer", f64::from(s.level));
            });
            let path = self.player.path();
            let none = path.is_some_and(|p| p.out_channels <= 2);
            let text = if none {
                "Esta saída só tem dois canais, então o corte não está agindo. Ele precisa de um \
                 dispositivo com saída separada para o subwoofer, configurado como 2.1, 5.1 ou 7.1 \
                 no Windows, ou de uma interface com quatro saídas."
            } else {
                "As caixas deixam de receber os graves abaixo do corte, e só o subwoofer os toca. \
                 Precisa de um dispositivo com saída separada para ele."
            };
            about(ui, text);
        }
        ui.add_space(6.0);
        let names = ["Esquerda", "Direita", "Subwoofer"];
        let shown = if s.sub { 3 } else { 2 };
        for (i, name) in names.into_iter().enumerate().take(shown) {
            ui.horizontal(|ui| {
                ui.add_sized([90.0, 20.0], Label::new(name).truncate());
                let slider = with_comma(Slider::new(&mut s.delay[i], speakers::DELAY))
                    .step_by(0.1)
                    .suffix(" ms");
                name_slider(
                    &ui.add(slider),
                    &format!("Atraso: {name}"),
                    f64::from(s.delay[i]),
                );
                let cm = s.delay[i] * CM_PER_MS;
                ui.label(RichText::new(format!("{cm:.0} cm")).color(theme().muted));
                ui.checkbox(&mut s.invert[i], "Inverter");
            });
        }
        if *s != Speakers::default() && ui.button("Voltar ao padrão").clicked() {
            *s = Speakers::default();
        }
        about(
            ui,
            "Atrase a caixa que está mais perto de você pela diferença de distância até a outra, e \
             o som das duas chega junto. Inverter troca a polaridade, para uma caixa ligada ao \
             contrário. Vale para músicas em mono e estéreo.",
        );
        self.shape(new);
    }
}

/// What a screen reader says of a slider.
fn name_slider(response: &eframe::egui::Response, name: &str, value: f64) {
    use eframe::egui::WidgetInfo;
    response.widget_info(|| WidgetInfo::slider(true, value, name));
}

/// Numbers with the comma of Portuguese, which is also taken when one is typed.
fn with_comma(slider: Slider<'_>) -> Slider<'_> {
    slider
        .custom_formatter(|v, _| crate::eq::decimal(v, 1))
        .custom_parser(|s| s.trim().replace(',', ".").parse().ok())
}
