//! Controls for a finger: nothing to tap is smaller than [`TOUCH`], as Android asks. Colours and
//! fonts are those of `widgets.rs`, so the themes look as on the PC.

use crate::icons::{self, Icon};
use crate::widgets::*;
use eframe::egui::{
    self, Align2, Color32, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, vec2,
};

/// The smallest thing to tap, in points.
pub const TOUCH: f32 = 48.0;

/// Lights a control while the finger is on it.
fn pressed(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.is_pointer_button_down_on() {
        ui.painter().rect_filled(rect, radius, theme().hover);
    }
}

/// Names a control for TalkBack.
fn named(response: Response, label: &str) -> Response {
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response
}

pub fn icon_button(ui: &mut Ui, icon: Icon, size: f32, color: Color32, label: &str) -> Response {
    let side = TOUCH.max(size + 16.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    pressed(ui, &response, rect, side / 2.0);
    icons::paint(ui.painter(), rect.center(), size, icon, color);
    named(response, label)
}

/// The accent disc of play and pause.
pub fn round_button(ui: &mut Ui, icon: Icon, side: f32, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let fill = if response.is_pointer_button_down_on() {
        theme().accent.gamma_multiply(0.8)
    } else {
        theme().accent
    };
    ui.painter().circle_filled(rect.center(), side / 2.0, fill);
    icons::paint(
        ui.painter(),
        rect.center(),
        side * 0.38,
        icon,
        theme().on_accent,
    );
    named(response, label)
}

/// A wide button with words, filled with the accent or only outlined.
pub fn pill(ui: &mut Ui, text: &str, filled: bool) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.into(), bold(16.0), Color32::PLACEHOLDER);
    let size = vec2(galley.size().x + 40.0, TOUCH);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let radius = TOUCH / 2.0;
    let (fill, ink) = if filled {
        (theme().accent, theme().on_accent)
    } else {
        (Color32::TRANSPARENT, theme().text)
    };
    ui.painter().rect_filled(rect, radius, fill);
    if !filled {
        let edge = Stroke::new(1.0, theme().line);
        (ui.painter()).rect_stroke(rect, radius, edge, StrokeKind::Inside);
    }
    pressed(ui, &response, rect, radius);
    let at = rect.center() - galley.size() / 2.0;
    ui.painter().galley(at, galley, ink);
    named(response, text)
}

/// A button `width` wide with a picture and words.
pub fn wide(ui: &mut Ui, icon: Icon, text: &str, filled: bool, width: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, TOUCH), Sense::click());
    let radius = TOUCH / 2.0;
    let (fill, ink) = if filled {
        (theme().accent, theme().on_accent)
    } else {
        (theme().surface, theme().text)
    };
    ui.painter().rect_filled(rect, radius, fill);
    pressed(ui, &response, rect, radius);
    let room = width - 16.0 - 18.0 - 8.0 - 12.0;
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), bold(15.5), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room.max(0.0));
    let galley = ui.painter().layout_job(job);
    let left = rect.center().x - (galley.size().x + 26.0) / 2.0;
    let middle = rect.center().y;
    icons::paint(
        ui.painter(),
        egui::pos2(left + 9.0, middle),
        17.0,
        icon,
        ink,
    );
    let at = egui::pos2(left + 26.0, middle - galley.size().y / 2.0);
    ui.painter().galley(at, galley, ink);
    named(response, text)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Start {
    InOrder,
    Shuffled,
}

/// "Tocar tudo" and "Aleatório" side by side, across the page.
pub fn play_all(ui: &mut Ui, text: &str) -> Option<Start> {
    let gap = 10.0;
    let width = ((ui.available_width() - gap) / 2.0).min(220.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let all = wide(ui, Icon::Play, text, true, width).clicked();
        let shuffled = wide(ui, Icon::Shuffle, "Aleatório", false, width).clicked();
        match (all, shuffled) {
            (true, _) => Some(Start::InOrder),
            (_, true) => Some(Start::Shuffled),
            _ => None,
        }
    })
    .inner
}

/// One choice of several side by side, lit when chosen.
pub fn chip(ui: &mut Ui, text: &str, chosen: bool) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.into(), body(15.0), Color32::PLACEHOLDER);
    // The finger gets the full height; the chip looks smaller.
    let size = vec2((galley.size().x + 28.0).max(TOUCH), TOUCH);
    let (place, response) = ui.allocate_exact_size(size, Sense::click());
    let rect = Rect::from_center_size(place.center(), vec2(size.x, 38.0));
    let (fill, ink) = if chosen {
        (theme().accent, theme().on_accent)
    } else {
        (theme().surface, theme().text)
    };
    ui.painter().rect_filled(rect, 20.0, fill);
    pressed(ui, &response, rect, 20.0);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    named(response, text)
}

/// The parts of a page side by side across it, the one that shows underlined. Gives the one that
/// was tapped.
pub fn parts(ui: &mut Ui, names: &[&str], shown: usize) -> Option<usize> {
    let font = |size: f32, i: usize| if i == shown { bold(size) } else { body(size) };
    let whole = ui.available_width();
    let measure = |ui: &Ui, size: f32| -> Vec<f32> {
        (names.iter().enumerate())
            .map(|(i, name)| {
                let text = (*name).to_string();
                let galley = (ui.painter()).layout_no_wrap(text, font(size, i), theme().text);
                galley.size().x
            })
            .collect()
    };
    // Each is wide enough for the finger and its word; what is left over is shared.
    let room = |widths: &[f32]| -> f32 { widths.iter().map(|w| (w + 6.0).max(TOUCH)).sum() };
    let mut size = 16.0;
    let mut widths = measure(ui, size);
    while size > 12.0 && room(&widths) > whole {
        size -= 0.5;
        widths = measure(ui, size);
    }
    let spare = ((whole - room(&widths)) / names.len() as f32).clamp(0.0, 28.0);
    let mut tapped = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, name) in names.iter().enumerate() {
            let (rect, response) = ui.allocate_exact_size(
                vec2((widths[i] + 6.0).max(TOUCH) + spare, TOUCH),
                Sense::click(),
            );
            pressed(ui, &response, rect, 8.0);
            let ink = if i == shown {
                theme().text
            } else {
                theme().muted
            };
            (ui.painter()).text(
                rect.center(),
                Align2::CENTER_CENTER,
                *name,
                font(size, i),
                ink,
            );
            if i == shown {
                let under = Rect::from_center_size(
                    rect.center_bottom() - vec2(0.0, 8.0),
                    vec2(widths[i], 2.5),
                );
                ui.painter().rect_filled(under, 1.0, theme().accent);
            }
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Tab, true, i == shown, *name)
            });
            if response.clicked() {
                tapped = Some(i);
            }
        }
    });
    tapped
}

/// A row as wide as the page, to tap. Returns its place for what is drawn in it.
pub fn row(ui: &mut Ui, height: f32) -> (Rect, Response) {
    let size = vec2(ui.available_width(), height.max(TOUCH));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    pressed(ui, &response, rect, 8.0);
    (rect, response)
}

/// A row that leads somewhere or chooses something, with its picture at the left and, when chosen,
/// a tick at the right.
pub fn choice(ui: &mut Ui, icon: Icon, title: &str, under: &str, chosen: bool) -> Response {
    let (rect, response) = row(ui, 64.0);
    let ink = if chosen { theme().accent } else { theme().text };
    let middle = rect.center().y;
    icons::paint(
        ui.painter(),
        egui::pos2(rect.left() + 20.0, middle),
        22.0,
        icon,
        ink,
    );
    let mut text = rect;
    text.min.x += 46.0;
    text.max.x -= if chosen { 36.0 } else { 6.0 };
    two_lines(ui, text, title, under, ink);
    if chosen {
        let at = egui::pos2(rect.right() - 18.0, middle);
        icons::paint(ui.painter(), at, 18.0, Icon::Check, ink);
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, chosen, title));
    response
}

/// A title and a line under it, cut to `width`, as in the lists.
pub fn two_lines(ui: &Ui, rect: Rect, title: &str, under: &str, ink: Color32) {
    let width = rect.width();
    let top = rect.left_center() - vec2(0.0, 21.0);
    line(ui.painter(), top, width, title, body(16.5), ink);
    let below = rect.left_center() + vec2(0.0, 2.0);
    line(ui.painter(), below, width, under, body(14.0), theme().muted);
}

/// A heading at the top of a page.
pub fn title(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(serif(28.0)).color(theme().text)).wrap());
}

/// A smaller heading inside a page.
pub fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(18.0);
    ui.label(RichText::new(text).font(bold(17.0)));
    ui.add_space(4.0);
}

/// Words that explain, in the muted colour.
pub fn note(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(14.5).color(theme().muted)).wrap());
}

/// A card for something the listener should do, with its button. True when it was tapped.
pub fn card(ui: &mut Ui, title: &str, text: &str, button: &str) -> bool {
    let frame = egui::Frame::new()
        .fill(theme().surface)
        .corner_radius(14)
        .inner_margin(16);
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).font(bold(17.0)));
            ui.add_space(4.0);
            note(ui, text);
            ui.add_space(10.0);
            pill(ui, button, true).clicked()
        })
        .inner
}

/// Paints `text` centred in `rect`.
pub fn centered(ui: &Ui, rect: Rect, text: &str, size: f32, ink: Color32) {
    let font = body(size);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font, ink);
}
