//! The signal path on screen: each stage from the file to the device, coloured by what it does to
//! the sound. Shown by the quality badge on Windows and by the player on Android.

use crate::library::Track;
use crate::output;
use crate::widgets::*;
use eframe::egui::{self, RichText, Sense, Ui, pos2, vec2};

/// The file as it starts the signal path; a lossy one also says its rate.
pub fn source_text(track: &Track) -> String {
    match track.bits {
        Some(_) => track.quality(),
        None => format!("{} / {} kHz", track.quality(), output::khz(track.rate)),
    }
}

/// Purple, green and orange that read on both dark and light themes.
pub fn tone_color(tone: output::Tone) -> egui::Color32 {
    let light = theme().light;
    match tone {
        output::Tone::Untouched if light => egui::Color32::from_rgb(0x7A, 0x4F, 0xD0),
        output::Tone::Untouched => egui::Color32::from_rgb(0xB0, 0x8C, 0xFF),
        output::Tone::Clean if light => egui::Color32::from_rgb(0x2E, 0x8B, 0x57),
        output::Tone::Clean => egui::Color32::from_rgb(0x5C, 0xC9, 0x8A),
        output::Tone::Changed if light => egui::Color32::from_rgb(0xC2, 0x5E, 0x10),
        output::Tone::Changed => egui::Color32::from_rgb(0xF0, 0xA0, 0x40),
    }
}

/// The stages from the file to the device, top to bottom, joined by a thin line.
pub fn signal_chain(ui: &mut Ui, path: Option<&output::SignalPath>, chain: &output::Chain) {
    let stages = output::stages(path, chain);
    let mut above: Option<egui::Pos2> = None;
    for stage in &stages {
        ui.horizontal_top(|ui| {
            let (spot, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
            let dot = spot.center();
            if let Some(top) = above {
                let stroke = egui::Stroke::new(1.5, theme().line);
                ui.painter()
                    .line_segment([pos2(dot.x, top.y + 6.0), pos2(dot.x, dot.y - 6.0)], stroke);
            }
            ui.painter().circle_filled(dot, 4.5, tone_color(stage.tone));
            above = Some(dot);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(RichText::new(stage.name).color(theme().muted).size(12.0));
                ui.add(egui::Label::new(RichText::new(&stage.text).size(14.0)).wrap());
            });
        });
        ui.add_space(6.0);
    }
    let said = output::summary(path, chain, &stages);
    let perfect = said == "Bit-perfect";
    let ink = if perfect { theme().gold } else { theme().text };
    ui.add_space(2.0);
    ui.label(RichText::new(said).color(ink).strong().size(14.0));
    ui.add_space(4.0);
}
