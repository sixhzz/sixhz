//! QR codes, for the links that a phone opens with its camera.

use eframe::egui::{self, Color32, Rect, Sense, Ui, Vec2, pos2, vec2};

/// The modules of a QR code, row by row; true is dark.
pub struct Qr {
    pub width: usize,
    pub dark: Vec<bool>,
}

pub fn make(text: &str) -> Option<Qr> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    Some(Qr {
        width: code.width(),
        dark: code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect(),
    })
}

/// Dark on white whatever the theme, with the quiet zone readers need, on whole pixels so every
/// module is sharp. `label` is what a screen reader says.
pub fn paint(ui: &mut Ui, code: &Qr, side: f32, label: &str) {
    const QUIET: usize = 4;
    let modules = code.width + 2 * QUIET;
    let ppp = ui.ctx().pixels_per_point();
    let pixels = (side * ppp / modules as f32).floor().max(2.0);
    let cell = pixels / ppp;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::splat(cell * modules as f32), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, label));
    let snap = |v: f32| (v * ppp).round() / ppp;
    let origin = pos2(snap(rect.left()), snap(rect.top()));
    let painter = ui.painter();
    painter.rect_filled(
        Rect::from_min_size(origin, rect.size()),
        6.0,
        Color32::WHITE,
    );
    let ink = Color32::from_rgb(0x11, 0x11, 0x11);
    for (y, row) in code.dark.chunks(code.width).enumerate() {
        let mut x = 0;
        while x < row.len() {
            if !row[x] {
                x += 1;
                continue;
            }
            // One shape for each run of dark modules, so no seams show between them.
            let start = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            let at = vec2((start + QUIET) as f32, (y + QUIET) as f32) * cell;
            let size = vec2((x - start) as f32, 1.0) * cell;
            painter.rect_filled(Rect::from_min_size(origin + at, size), 0.0, ink);
        }
    }
}
