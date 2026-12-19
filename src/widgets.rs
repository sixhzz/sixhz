//! Colours, fonts and the small set of controls the app is built from.

pub use crate::theme::{Theme, theme};
use eframe::egui::{
    self, Align2, Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Key, Modifiers, Painter, Pos2, Rect, Response, Role, Sense, Stroke,
    StrokeKind, Tooltip, Ui, Vec2, WidgetInfo, pos2, text::CCursor, text::LayoutJob,
    text::TextWrapping, vec2,
};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

/// Glyphs of the Segoe icon fonts that come with Windows.
pub mod icon {
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const PREVIOUS: &str = "\u{E892}";
    pub const NEXT: &str = "\u{E893}";
    pub const SHUFFLE: &str = "\u{E8B1}";
    pub const REPEAT_ALL: &str = "\u{E8EE}";
    pub const REPEAT_ONE: &str = "\u{E8ED}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const MOON: &str = "\u{E708}";
    pub const HEART: &str = "\u{EB51}";
    pub const HEART_FULL: &str = "\u{EB52}";
    pub const SEARCH: &str = "\u{E721}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const HOME: &str = "\u{E80F}";
    pub const ALBUM: &str = "\u{E93C}";
    pub const ARTIST: &str = "\u{E77B}";
    pub const TRACK: &str = "\u{EC4F}";
    pub const ADD: &str = "\u{E710}";
    pub const EDIT: &str = "\u{E70F}";
    pub const DELETE: &str = "\u{E74D}";
    pub const CLOSE: &str = "\u{E711}";
    pub const MORE: &str = "\u{E712}";
    pub const QUEUE: &str = "\u{E8FD}";
    pub const MINI: &str = "\u{EE49}";
    pub const FULL_WINDOW: &str = "\u{EE47}";
    pub const PLAYLIST: &str = "\u{E90B}";
    pub const BACK: &str = "\u{E72B}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const CLOUD: &str = "\u{E753}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const CHART: &str = "\u{E9D2}";
    pub const VIBE: &str = "\u{E9D9}";
    pub const EQUALIZER: &str = "\u{E9E9}";
    pub const UP: &str = "\u{E70E}";
    pub const DOWN: &str = "\u{E70D}";
    pub const DOWNLOAD: &str = "\u{E896}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PEOPLE: &str = "\u{E716}";
    pub const LEFT: &str = "\u{E76B}";
    pub const RIGHT: &str = "\u{E76C}";
}

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn serif(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("serif".into()))
}

pub fn glyph(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

/// The fonts of the system, best first: for the text, the bold text, the serif headings and the
/// icons. Android has no icon font: the phone draws its icons.
#[cfg(windows)]
const FONTS: [&[&str]; 4] = [
    &["segoeui.ttf"],
    &["seguisb.ttf", "segoeuib.ttf"],
    &["georgia.ttf"],
    &["SegoeIcons.ttf", "segmdl2.ttf"],
];
#[cfg(target_os = "android")]
const FONTS: [&[&str]; 4] = [
    &["Roboto-Regular.ttf"],
    &[
        "Roboto-Medium.ttf",
        "RobotoStatic-Medium.ttf",
        "Roboto-Regular.ttf",
    ],
    &["NotoSerif-Regular.ttf"],
    &[],
];

fn font_folder() -> PathBuf {
    if cfg!(target_os = "android") {
        return PathBuf::from("/system/fonts");
    }
    std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from("C:/Windows"), PathBuf::from)
        .join("Fonts")
}

/// The fonts of the system that the card to share is written with.
#[derive(Clone, Copy)]
pub enum Face {
    Text,
    Strong,
    Serif,
}

pub fn font_file(face: Face) -> Option<Vec<u8>> {
    let dir = font_folder();
    let mut files = FONTS[face as usize].iter();
    files.find_map(|file| std::fs::read(dir.join(file)).ok())
}

/// Fonts with the letters that those do not have, such as Japanese, Korean and Chinese.
pub fn other_fonts() -> Vec<PathBuf> {
    const OTHERS: &[&str] = if cfg!(target_os = "android") {
        &[
            "NotoSansCJK-Regular.ttc",
            "NotoSansArabic-Regular.ttf",
            "NotoSansHebrew-Regular.ttf",
            "NotoSansThai-Regular.ttf",
            "NotoSansSymbols-Regular-Subsetted.ttf",
        ]
    } else {
        &[
            "segoeui.ttf",
            "YuGothM.ttc",
            "malgun.ttf",
            "msyh.ttc",
            "LeelawUI.ttf",
            "seguisym.ttf",
        ]
    };
    let dir = font_folder();
    OTHERS.iter().map(|file| dir.join(file)).collect()
}

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let dir = font_folder();
    let mut add = |family: FontFamily, files: &[&str]| {
        let mut names = Vec::new();
        for file in files {
            if let Ok(bytes) = std::fs::read(dir.join(file)) {
                fonts
                    .font_data
                    .insert(file.to_string(), Arc::new(FontData::from_owned(bytes)));
                names.push(file.to_string());
                break;
            }
        }
        // Without the Windows font the family still exists, with egui's own typeface.
        names.extend(fallback.iter().cloned());
        fonts.families.insert(family, names);
    };
    let [text, strong, heading, icons] = FONTS;
    add(FontFamily::Proportional, text);
    add(FontFamily::Name("bold".into()), strong);
    add(FontFamily::Name("serif".into()), heading);
    add(FontFamily::Name("icons".into()), icons);
    ctx.set_fonts(fonts);
}

/// Gives egui, and the window's title bar, the colours of the current theme.
pub fn install_theme(ctx: &Context) {
    let (base, bar) = if theme().light {
        (egui::Theme::Light, egui::SystemTheme::Light)
    } else {
        (egui::Theme::Dark, egui::SystemTheme::Dark)
    };
    ctx.set_theme(base);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(bar));
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        v.panel_fill = theme().bg;
        v.window_fill = theme().surface;
        v.window_stroke = Stroke::new(1.0, theme().line);
        v.extreme_bg_color = theme().side;
        v.override_text_color = Some(theme().text);
        v.selection.bg_fill = theme().accent.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, theme().text);
        v.hyperlink_color = theme().accent;
        let round = CornerRadius::same(6);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = round;
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, theme().line);
        v.widgets.inactive.weak_bg_fill = theme().surface;
        v.widgets.inactive.bg_fill = theme().line;
        v.widgets.hovered.weak_bg_fill = theme().hover;
        v.widgets.hovered.bg_fill = theme().hover;
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.widgets.active.weak_bg_fill = theme().line;
        v.widgets.open.weak_bg_fill = theme().hover;
        // Buttons and headings are not text to copy. Paths and errors turn this on again.
        style.interaction.selectable_labels = false;
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 7.0);
        style.spacing.interact_size.y = 30.0;
        for (text, font) in [
            (egui::TextStyle::Body, body(14.0)),
            (egui::TextStyle::Button, body(14.0)),
            (egui::TextStyle::Small, body(12.0)),
            (egui::TextStyle::Heading, serif(30.0)),
        ] {
            style.text_styles.insert(text, font);
        }
    });
}

/// Paints one line, cut with an ellipsis when it does not fit. All of it is then shown under the
/// pointer. Returns the space it took.
pub fn line(
    painter: &Painter,
    left_top: Pos2,
    width: f32,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    line_at(painter, left_top, width, text, font, color, 0.0)
}

/// A [`line`] in the middle of its width.
pub fn centered_line(
    painter: &Painter,
    left_top: Pos2,
    width: f32,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    line_at(painter, left_top, width, text, font, color, 0.5)
}

fn line_at(
    painter: &Painter,
    left_top: Pos2,
    width: f32,
    text: &str,
    font: FontId,
    color: Color32,
    align: f32,
) -> Rect {
    paint_line(painter, left_top, width, text, font, color, align).0
}

fn paint_line(
    painter: &Painter,
    left_top: Pos2,
    width: f32,
    text: &str,
    font: FontId,
    color: Color32,
    align: f32,
) -> (Rect, Arc<egui::Galley>) {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    let galley = painter.layout_job(job);
    let spare = (width - galley.size().x).max(0.0);
    let left_top = left_top + vec2((spare * align).round(), 0.0);
    let rect = Rect::from_min_size(left_top, galley.size());
    painter.galley(left_top, galley.clone(), color);
    if galley.elided {
        show_whole(painter, rect, text);
    }
    (rect, galley)
}

/// A [`line`] of names where each name is a link of its own, and what is between them plain text.
/// `names` are where the names are in `text`. Returns which one was clicked.
pub fn names_line(
    ui: &Ui,
    left_top: Pos2,
    width: f32,
    (text, names): (&str, &[Range<usize>]),
    (font, color): (FontId, Color32),
    id: egui::Id,
    label: impl Fn(&str) -> String,
) -> Option<usize> {
    let (rect, galley) = paint_line(ui.painter(), left_top, width, text, font, color, 0.0);
    let x = |byte: usize| {
        let chars = text[..byte].chars().count();
        galley.pos_from_cursor(CCursor::new(chars)).min.x
    };
    let mut clicked = None;
    for (k, r) in names.iter().enumerate() {
        let Some(name) = text.get(r.clone()) else {
            continue;
        };
        // A name cut off at the end is a link as far as it shows.
        let (from, to) = (x(r.start), x(r.end).min(galley.size().x));
        if to - from < 1.0 {
            continue;
        }
        let place = Rect::from_x_y_ranges(rect.left() + from..=rect.left() + to, rect.y_range());
        if link(ui, place, id.with(k), Sense::click(), color, &label(name)).clicked() {
            clicked = Some(k);
        }
    }
    clicked
}

/// The tooltip of a line that was cut, with the manners of egui's own: it waits for the pointer to
/// rest, then stays while the pointer is on the line.
fn show_whole(painter: &Painter, rect: Rect, text: &str) {
    let (ctx, layer) = (painter.ctx(), painter.layer_id());
    let Some(pointer) = ctx.pointer_hover_pos() else {
        return;
    };
    let visible = rect.intersect(painter.clip_rect());
    if !visible.contains(pointer) || ctx.layer_id_at(pointer) != Some(layer) {
        return;
    }
    let id = layer.id.with(("whole", text, rect.top() as i32));
    if !Tooltip::was_tooltip_open_last_frame(ctx, id) {
        let (rested, busy) = ctx.input(|i| {
            let p = &i.pointer;
            let rested = p.time_since_last_movement().min(p.time_since_last_click());
            (rested.min(i.time_since_last_scroll()), p.any_down())
        });
        let wait = ctx.global_style().interaction.tooltip_delay - rested;
        if wait > 0.0 {
            return ctx.request_repaint_after_secs(wait);
        }
        if busy {
            return;
        }
    } else if ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    Tooltip::always_open(ctx.clone(), layer, id, visible).show(|ui| ui.label(text));
}

/// Makes a painted line lead somewhere: underlined under the pointer, with a name that says where.
pub fn link(
    ui: &Ui,
    line: Rect,
    id: egui::Id,
    sense: Sense,
    color: Color32,
    label: &str,
) -> Response {
    let response = ui.interact(line, id, sense);
    if response.hovered() {
        let y = line.bottom() - 1.0;
        ui.painter()
            .hline(line.x_range(), y, Stroke::new(1.0, color));
    }
    focus_ring(ui, &response, line.expand2(vec2(3.0, 0.0)), 4.0);
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Link, enabled, label));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.0),
            radius,
            Stroke::new(1.5, theme().text),
            StrokeKind::Outside,
        );
    }
}

/// Makes a hand-painted area behave and read as a button.
pub fn as_button(ui: &Ui, response: Response, label: &str) -> Response {
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn paint_icon_button(
    ui: &Ui,
    rect: Rect,
    response: &Response,
    symbol: &str,
    size: f32,
    color: Color32,
) {
    let radius = rect.height() / 2.0;
    if response.hovered() {
        ui.painter()
            .circle_filled(rect.center(), radius, theme().hover);
    }
    let color = if !ui.is_enabled() {
        color.gamma_multiply(0.4)
    } else if response.hovered() && color == theme().muted {
        theme().text
    } else {
        color
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        glyph(size),
        color,
    );
    focus_ring(ui, response, rect, radius);
}

pub fn icon_button(ui: &mut Ui, symbol: &str, size: f32, color: Color32, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size + 18.0), Sense::click());
    paint_icon_button(ui, rect, &response, symbol, size, color);
    as_button(ui, response, label).on_hover_text(label)
}

/// The one filled button of a page.
pub fn primary_button(ui: &mut Ui, symbol: &str, label: &str) -> Response {
    filled_button(ui, symbol, label, theme().accent, theme().on_accent)
}

/// A primary button for a background where the accent colour would not stand out.
pub fn filled_button(
    ui: &mut Ui,
    symbol: &str,
    label: &str,
    fill: Color32,
    ink: Color32,
) -> Response {
    pill(ui, symbol, label, fill, ink, Stroke::NONE)
}

pub fn secondary_button(ui: &mut Ui, symbol: &str, label: &str) -> Response {
    outline_button(ui, symbol, label, theme().text, theme().line)
}

/// A secondary button for a background where its usual outline would not show.
pub fn outline_button(
    ui: &mut Ui,
    symbol: &str,
    label: &str,
    ink: Color32,
    outline: Color32,
) -> Response {
    let stroke = Stroke::new(1.0, outline);
    pill(ui, symbol, label, Color32::TRANSPARENT, ink, stroke)
}

fn pill(
    ui: &mut Ui,
    symbol: &str,
    label: &str,
    fill: Color32,
    ink: Color32,
    stroke: Stroke,
) -> Response {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_string(), bold(14.0), ink);
    let icon_space = if symbol.is_empty() { 0.0 } else { 24.0 };
    let size = vec2(text.size().x + icon_space + 36.0, 38.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = match (response.hovered(), fill == Color32::TRANSPARENT) {
        (true, true) => ink.gamma_multiply(0.12),
        (true, false) => fill.lerp_to_gamma(ink, 0.12),
        _ => fill,
    };
    let painter = ui.painter();
    painter.rect(rect, 19.0, fill, stroke, StrokeKind::Inside);
    let x = rect.left() + 18.0;
    if !symbol.is_empty() {
        painter.text(
            pos2(x + 7.0, rect.center().y),
            Align2::CENTER_CENTER,
            symbol,
            glyph(14.0),
            ink,
        );
    }
    let y = rect.center().y - text.size().y / 2.0;
    painter.galley(pos2(x + icon_space, y), text, ink);
    focus_ring(ui, &response, rect, 19.0);
    as_button(ui, response, label)
}

/// Which arrow keys move a control.
#[derive(Clone, Copy, PartialEq)]
pub enum Arrows {
    Horizontal,
    Vertical,
    All,
}

/// The steps that the arrow keys ask of a focused control. They move it, and not the focus.
pub fn arrow_steps(ui: &Ui, response: &Response, arrows: Arrows) -> f32 {
    if !response.has_focus() {
        return 0.0;
    }
    let (across, along) = (arrows != Arrows::Vertical, arrows != Arrows::Horizontal);
    let filter = egui::EventFilter {
        horizontal_arrows: across,
        vertical_arrows: along,
        ..Default::default()
    };
    ui.memory_mut(|m| m.set_focus_lock_filter(response.id, filter));
    ui.input_mut(|i| {
        let mut steps = 0.0;
        for (key, on, step) in [
            (Key::ArrowRight, across, 1.0),
            (Key::ArrowLeft, across, -1.0),
            (Key::ArrowUp, along, 1.0),
            (Key::ArrowDown, along, -1.0),
        ] {
            if on {
                steps += step * i.count_and_consume_key(Modifiers::NONE, key) as f32;
            }
        }
        steps
    })
}

fn slider_track(rect: Rect) -> Rect {
    Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 4.0))
}

/// The value of a [`slider`] that takes up `rect`, at this point.
pub fn slider_value(rect: Rect, x: f32) -> f32 {
    let track = slider_track(rect);
    ((x - track.left()) / track.width()).clamp(0.0, 1.0)
}

/// A small note above a [`slider`], over the point where it has this value.
pub fn slider_note(ui: &Ui, slider: &Response, value: f32, text: String) {
    let x = egui::lerp(slider_track(slider.rect).x_range(), value.clamp(0.0, 1.0));
    egui::Area::new(slider.id.with("note"))
        .order(egui::Order::Tooltip)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(x, slider.rect.top() - 2.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(theme().surface)
                .stroke(Stroke::new(1.0, theme().line))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    let text = egui::RichText::new(text).size(12.0);
                    ui.add(egui::Label::new(text).extend());
                });
        });
}

/// A thin track with a knob, from 0 to 1. Returns the new value while it is being changed. An arrow
/// key changes it by `step`.
pub fn slider(
    ui: &mut Ui,
    width: f32,
    value: f32,
    step: f32,
    label: &str,
) -> (Response, Option<f32>) {
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
    let track = slider_track(rect);
    let mut changed = None;
    let steps = arrow_steps(ui, &response, Arrows::All);
    if (response.dragged() || response.clicked() || response.drag_started())
        && let Some(p) = response.interact_pointer_pos()
    {
        changed = Some(slider_value(rect, p.x));
        response.mark_changed();
    } else if steps != 0.0 {
        changed = Some((value + steps * step).clamp(0.0, 1.0));
        response.mark_changed();
    }
    let shown = changed.unwrap_or(value).clamp(0.0, 1.0);
    let x = egui::lerp(track.x_range(), shown);
    let active = response.hovered() || response.dragged() || response.has_focus();
    let painter = ui.painter();
    painter.rect_filled(track, 2.0, theme().line);
    let filled = Rect::from_min_max(track.min, pos2(x, track.max.y));
    painter.rect_filled(
        filled,
        2.0,
        if active { theme().accent } else { theme().text },
    );
    if active {
        painter.circle_filled(pos2(x, track.center().y), 6.0, theme().text);
    }
    focus_ring(ui, &response, rect, 6.0);
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::slider(enabled, shown as f64, label));
    (response.on_hover_cursor(CursorIcon::PointingHand), changed)
}

/// The colours of the mark, from left to right: the same in every theme, like the icon.
const MARK: [Color32; 3] = [
    Color32::from_rgb(0xff, 0xb6, 0x48),
    Color32::from_rgb(0xff, 0x4f, 0x7b),
    Color32::from_rgb(0x8b, 0x5c, 0xf6),
];

fn mark_color(t: f32) -> Color32 {
    if t < 0.5 {
        MARK[0].lerp_to_gamma(MARK[1], t * 2.0)
    } else {
        MARK[1].lerp_to_gamma(MARK[2], t * 2.0 - 1.0)
    }
}

/// The app's mark: one cycle of a sine wave and its six samples, the picture of digital sound.
/// `assets/make-icon.mjs` draws the same shape for the icon.
pub fn logo(painter: &Painter, center: Pos2, size: f32) {
    logo_in(painter, center, size, theme());
}

fn logo_in(painter: &Painter, center: Pos2, size: f32, theme: &Theme) {
    let (left, width, amp) = (-0.44, 0.88, 0.3);
    let at = |t: f32| {
        let y = -amp * (std::f32::consts::TAU * t).sin();
        center + vec2(left + width * t, y) * size
    };
    // Small, the stems and the rings would blur: like the small icons, a heavier wave and plain dots.
    let small = size < 48.0;
    let samples = (0..6).map(|i| (i as f32 + 0.5) / 6.0);
    if !small {
        // Samples first, so the wave runs over the foot of each stem.
        for t in samples.clone() {
            let foot = pos2(at(t).x, center.y);
            let color = mark_color(t).gamma_multiply(0.55);
            painter.line_segment([foot, at(t)], Stroke::new(0.035 * size, color));
        }
    }
    // Round dots close together make a thick line with round ends, in a colour that changes.
    let line = if small { 0.065 } else { 0.05 } * size;
    let steps = (size * 1.5).max(24.0) as usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        painter.circle_filled(at(t), line, mark_color(t));
    }
    for t in samples {
        if small {
            painter.circle_filled(at(t), (0.055 * size).max(1.5), theme.text);
        } else {
            painter.circle_filled(at(t), 0.075 * size, mark_color(t));
            painter.circle_filled(at(t), 0.04 * size, theme.text);
        }
    }
}

/// A small picture of the app in a theme, with its name below.
pub fn theme_tile(ui: &mut Ui, shown: &Theme, chosen: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(116.0, 100.0), Sense::click());
    let picture = Rect::from_min_size(rect.min + vec2(3.0, 3.0), vec2(110.0, 68.0));
    let p = ui.painter();
    p.rect_filled(picture, 8.0, shown.bg);
    let side = Rect::from_min_size(picture.min, vec2(34.0, picture.height()));
    let left = CornerRadius {
        nw: 8,
        sw: 8,
        ne: 0,
        se: 0,
    };
    p.rect_filled(side, left, shown.side);
    logo_in(p, side.center(), 22.0, shown);
    let bar = |x: f32, y: f32, width: f32, height: f32, color| {
        let at = picture.min + vec2(x, y);
        p.rect_filled(Rect::from_min_size(at, vec2(width, height)), 2.0, color);
    };
    bar(44.0, 11.0, 54.0, 20.0, shown.surface);
    bar(44.0, 37.0, 44.0, 4.0, shown.text);
    bar(44.0, 45.0, 30.0, 4.0, shown.muted);
    bar(44.0, 55.0, 24.0, 5.0, shown.accent);
    bar(72.0, 55.0, 12.0, 5.0, shown.gold);
    let edge = if chosen {
        Stroke::new(2.0, theme().accent)
    } else if response.hovered() || response.has_focus() {
        Stroke::new(1.0, theme().text)
    } else {
        Stroke::new(1.0, theme().line)
    };
    p.rect_stroke(picture, 8.0, edge, StrokeKind::Outside);
    focus_ring(ui, &response, picture.expand(2.0), 10.0);
    let (font, ink) = if chosen {
        (bold(13.0), theme().text)
    } else {
        (body(13.0), theme().muted)
    };
    let at = pos2(picture.center().x, picture.bottom() + 6.0);
    p.text(at, Align2::CENTER_TOP, shown.name, font, ink);
    as_button(ui, response, &format!("Tema {}", shown.name))
}

/// Stands in for a missing cover: a colour of its own per album and the initial of the title.
pub fn blank_cover(painter: &Painter, rect: Rect, radius: f32, title: &str) {
    let hash = title
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    let hue = (hash % 360) as f32 / 360.0;
    let fill: Color32 = egui::ecolor::Hsva::new(hue, 0.5, 0.13, 1.0).into();
    painter.rect_filled(rect, radius, fill);
    let initial: String = title
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or("♪".into(), |c| c.to_uppercase().collect());
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial,
        serif(rect.height() * 0.42),
        // The covers are dark in every theme.
        Color32::from_gray(190),
    );
}

pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn long_time(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round() as u64;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{} min", m.max(1)),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A heading inside a part of the settings, with room above it unless it comes first.
pub fn topic(ui: &mut Ui, text: impl Into<String>) {
    if ui.min_rect().height() > 1.0 {
        ui.add_space(16.0);
    }
    ui.label(egui::RichText::new(text).font(bold(15.0)));
    ui.add_space(2.0);
}

/// A part of the settings: a panel with its name on top. Gives where it was drawn.
pub fn card(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) -> egui::Rect {
    let frame = egui::Frame::new()
        .fill(theme().surface)
        .stroke(egui::Stroke::new(1.0, theme().line))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(22, 18));
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new(name).font(serif(22.0)));
        ui.add_space(6.0);
        ui.scope(add);
    });
    ui.add_space(14.0);
    shown.response.rect
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_counts_read_naturally() {
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(3661.0), "1:01:01");
        assert_eq!(long_time(20.0), "1 min");
        assert_eq!(long_time(3900.0), "1 h 5 min");
        assert_eq!(long_time(7200.0), "2 h");
        assert_eq!(count(1, "faixa", "faixas"), "1 faixa");
        assert_eq!(count(0, "faixa", "faixas"), "0 faixas");
    }
}
