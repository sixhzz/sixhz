//! The mini player: the same window made small and kept above the others, with only what plays.
//! One window rather than a second viewport: with glow a second window needs its own GL context
//! and textures, and the covers, keys and taskbar buttons stay with the main window as they are.

use crate::app::App;
use crate::widgets::*;
use crate::window::{Place, SMALLEST};
use eframe::egui::{
    self, Color32, Context, CursorIcon, Mesh, PointerButton, Rect, Sense, Ui, Vec2,
    ViewportCommand, WindowLevel, pos2, vec2,
};
use serde::{Deserialize, Serialize};

/// In points: one strip with the cover, the names and the buttons.
pub const COMPACT: Vec2 = vec2(320.0, 96.0);
/// With the cover big.
pub const EXPANDED: Vec2 = vec2(320.0, 320.0);
/// From this height on the cover is shown big.
const TALL: f32 = 200.0;
const MARGIN: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MiniPlace {
    /// Of the frame, in pixels, as in [`Place`].
    pub position: Option<[i32; 2]>,
    pub expanded: bool,
}

#[derive(Default)]
pub struct Mini {
    /// The window is the mini player.
    pub on: bool,
    /// Asked by the button or the shortcut, done at the start of the next frame.
    pub toggle: bool,
    seeking: Option<f32>,
    /// The zoom the window was sized for.
    zoom: f32,
}

fn size(expanded: bool) -> Vec2 {
    if expanded { EXPANDED } else { COMPACT }
}

/// What makes the full window, now `normal`, the mini player. `at` is where the mini player was,
/// if that is still on a monitor; `ppp` the pixels per point.
pub fn enter(
    normal: &Place,
    mini: &MiniPlace,
    at: Option<[i32; 2]>,
    ppp: f32,
) -> Vec<ViewportCommand> {
    let mut commands = Vec::new();
    if normal.maximized {
        commands.push(ViewportCommand::Maximized(false));
    }
    commands.extend([
        ViewportCommand::Decorations(false),
        ViewportCommand::MinInnerSize(COMPACT),
        ViewportCommand::InnerSize(size(mini.expanded)),
    ]);
    if let Some([x, y]) = at {
        commands.push(ViewportCommand::OuterPosition(
            pos2(x as f32, y as f32) / ppp,
        ));
    }
    commands.push(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
    commands
}

/// What brings back the full window as `normal` keeps it, sizes without the zoom and the
/// position in pixels. `reachable`: its position is still on a monitor.
pub fn leave(normal: &Place, reachable: bool, zoom: f32, ppp: f32) -> Vec<ViewportCommand> {
    // The frame first, then the size and the place, which are of the window with its frame.
    let mut commands = vec![
        ViewportCommand::WindowLevel(WindowLevel::Normal),
        ViewportCommand::Decorations(true),
        ViewportCommand::MinInnerSize(Vec2::from(SMALLEST) / zoom),
        ViewportCommand::InnerSize(Vec2::from(normal.size) / zoom),
    ];
    if let Some([x, y]) = normal.position.filter(|_| reachable) {
        commands.push(ViewportCommand::OuterPosition(
            pos2(x as f32, y as f32) / ppp,
        ));
    }
    if normal.maximized {
        commands.push(ViewportCommand::Maximized(true));
    }
    commands
}

/// Where everything goes in a mini player of this size.
#[derive(Debug, PartialEq)]
pub struct Layout {
    pub expanded: bool,
    pub cover: Rect,
    pub title: Rect,
    pub artist: Rect,
    pub previous: Rect,
    pub play: Rect,
    pub next: Rect,
    pub progress: Rect,
    pub grow: Rect,
    pub full: Rect,
    /// Dragged to make the window taller or shorter.
    pub grip: Rect,
    /// Over the big cover, so that the names and buttons can be read.
    pub shade: Option<Rect>,
}

pub fn layout(window: Rect) -> Layout {
    if window.height() >= TALL {
        expanded(window)
    } else {
        compact(window)
    }
}

/// The cover on the left; the names and, under them, the buttons and the position.
fn compact(r: Rect) -> Layout {
    let side = (r.height() - 2.0 * MARGIN).min(72.0);
    let top = r.center().y - side / 2.0;
    let cover = Rect::from_min_size(pos2(r.left() + MARGIN, top), Vec2::splat(side));
    let (x, right) = (cover.right() + MARGIN, r.right() - MARGIN);
    let full = Rect::from_min_size(pos2(right - 24.0, top - 2.0), Vec2::splat(24.0));
    let grow = full.translate(vec2(-26.0, 0.0));
    let names = grow.left() - 4.0;
    let y = cover.bottom() - 16.0;
    let previous = Rect::from_center_size(pos2(x + 12.0, y), Vec2::splat(28.0));
    let play = Rect::from_center_size(pos2(previous.right() + 19.0, y), Vec2::splat(34.0));
    let next = Rect::from_center_size(pos2(play.right() + 16.0, y), Vec2::splat(28.0));
    Layout {
        expanded: false,
        cover,
        title: Rect::from_min_max(pos2(x, top), pos2(names, top + 19.0)),
        artist: Rect::from_min_max(pos2(x, top + 20.0), pos2(names, top + 37.0)),
        previous,
        play,
        next,
        progress: Rect::from_min_max(pos2(next.right() + 8.0, y - 10.0), pos2(right, y + 10.0)),
        grow,
        full,
        grip: Rect::from_min_max(pos2(r.left(), r.bottom() - 5.0), r.max),
        shade: None,
    }
}

/// The cover fills the window; the names, the position and the buttons are over its foot.
fn expanded(r: Rect) -> Layout {
    let cover = Rect::from_center_size(r.center(), Vec2::splat(r.width().max(r.height())));
    let full = Rect::from_min_size(
        pos2(r.right() - MARGIN - 28.0, r.top() + MARGIN),
        Vec2::splat(28.0),
    );
    let y = r.bottom() - 32.0;
    let play = Rect::from_center_size(pos2(r.center().x, y), Vec2::splat(40.0));
    let progress = Rect::from_min_max(
        pos2(r.left() + MARGIN, y - 54.0),
        pos2(r.right() - MARGIN, y - 34.0),
    );
    let artist = Rect::from_min_size(
        pos2(progress.left() + 4.0, progress.top() - 19.0),
        vec2(progress.width() - 8.0, 17.0),
    );
    let title = artist.translate(vec2(0.0, -22.0));
    Layout {
        expanded: true,
        cover,
        title: Rect::from_min_max(title.min, pos2(title.right(), title.top() + 20.0)),
        artist,
        previous: Rect::from_center_size(pos2(play.center().x - 56.0, y), Vec2::splat(32.0)),
        play,
        next: Rect::from_center_size(pos2(play.center().x + 56.0, y), Vec2::splat(32.0)),
        progress,
        grow: full.translate(vec2(-34.0, 0.0)),
        full,
        grip: Rect::from_min_max(pos2(r.left(), r.bottom() - 5.0), r.max),
        shade: Some(Rect::from_min_max(
            pos2(r.left(), title.top() - 64.0),
            r.max,
        )),
    }
}

impl App {
    /// Draws the mini player, or nothing while the window changes. False when the full window
    /// is to be drawn.
    pub fn mini_frame(&mut self, ui: &mut Ui, frame: &eframe::Frame) -> bool {
        if std::mem::take(&mut self.mini.toggle) {
            self.switch_mini(ui.ctx(), frame);
            // This frame still has the old size: only the background, so that nothing jumps.
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme().side);
            return true;
        }
        if self.mini.on {
            self.mini_player(ui);
        }
        self.mini.on
    }

    fn switch_mini(&mut self, ctx: &Context, frame: &eframe::Frame) {
        let ppp = ctx.pixels_per_point();
        let normal = self.settings.window;
        let commands = if self.mini.on {
            leave(
                &normal,
                normal.is_on_a_monitor(frame),
                self.settings.zoom,
                ppp,
            )
        } else {
            let mini = self.settings.mini;
            let spot = Place {
                size: COMPACT.into(),
                position: mini.position,
                maximized: false,
            };
            let at = mini.position.filter(|_| spot.is_on_a_monitor(frame));
            enter(&normal, &mini, at, ppp)
        };
        self.mini.on = !self.mini.on;
        self.mini.zoom = self.settings.zoom;
        self.mini.seeking = None;
        for command in commands {
            ctx.send_viewport_cmd(command);
        }
        round_corners(frame, self.mini.on);
        ctx.request_repaint();
    }

    /// Remembers where the mini player is and how tall, as the full window does in `follow`.
    pub fn follow_mini(&mut self, frame: &eframe::Frame) {
        let Some(window) = frame.winit_window() else {
            return;
        };
        // Still the full window, or out of sight.
        if window.is_decorated() || window.is_minimized() == Some(true) {
            return;
        }
        let ppp = window.scale_factor() as f32 * self.settings.zoom;
        let place = MiniPlace {
            position: window.outer_position().ok().map(|p| [p.x, p.y]),
            expanded: window.inner_size().height as f32 / ppp >= TALL,
        };
        if place != self.settings.mini {
            self.settings.mini = place;
            self.changed();
        }
    }

    fn mini_player(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // The window is sized in points, which the zoom changes.
        if self.mini.zoom != self.settings.zoom {
            self.mini.zoom = self.settings.zoom;
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(COMPACT));
            let size = size(self.settings.mini.expanded);
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
        let window = ui.max_rect();
        ui.painter().rect_filled(window, 0.0, theme().side);
        let l = layout(window);
        // Anywhere that is not a button moves the window, which has no title bar.
        let drag = ui.interact(
            window,
            ui.scope_id().with("mini-drag"),
            Sense::click_and_drag(),
        );
        if drag.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        let grip = ui.interact(l.grip, ui.scope_id().with("mini-grip"), Sense::drag());
        if grip.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(
                egui::viewport::ResizeDirection::South,
            ));
        }
        grip.on_hover_cursor(CursorIcon::ResizeVertical);

        let current = self.player.current();
        let radius = if l.expanded { 0.0 } else { 6.0 };
        match &current {
            Some(entry) => self.track_cover(ui, l.cover, radius, &entry.track),
            None => {
                ui.painter().rect_filled(l.cover, radius, theme().surface);
                logo(ui.painter(), l.cover.center(), l.cover.width() * 0.4);
            }
        }
        if let Some(shade) = l.shade {
            paint_shade(ui.painter(), shade, theme().side);
        }
        self.mini_names(ui, &l, current.as_ref().map(|e| &*e.track));
        self.mini_buttons(ui, &l, current.is_some());
        let total = current.map_or(0.0, |e| e.track.seconds);
        self.mini_seek(ui, l.progress, total);
    }

    fn mini_names(&self, ui: &Ui, l: &Layout, track: Option<&crate::library::Track>) {
        let (title, artist) = match track {
            Some(t) => (t.title.as_str(), t.artist.as_str()),
            None => ("Nada tocando", ""),
        };
        let paint = if l.expanded { centered_line } else { line };
        let size = if l.expanded { 15.0 } else { 13.5 };
        let painter = ui.painter();
        paint(
            painter,
            l.title.min,
            l.title.width(),
            title,
            bold(size),
            theme().text,
        );
        let (width, ink) = (l.artist.width(), theme().muted);
        paint(painter, l.artist.min, width, artist, body(size - 1.5), ink);
    }

    fn mini_buttons(&mut self, ui: &mut Ui, l: &Layout, playing_something: bool) {
        let over_cover = l.expanded;
        let (grow, label) = if l.expanded {
            (icon::UP, "Diminuir o mini player")
        } else {
            (icon::DOWN, "Mostrar a capa grande")
        };
        if small_button(ui, l.grow, grow, theme().text, label, over_cover) {
            let expanded = !l.expanded;
            self.settings.mini.expanded = expanded;
            self.changed();
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::InnerSize(size(expanded)));
        }
        let label = "Voltar à janela completa";
        if small_button(
            ui,
            l.full,
            icon::FULL_WINDOW,
            theme().text,
            label,
            over_cover,
        ) {
            self.mini.toggle = true;
            ui.ctx().request_repaint();
        }
        ui.add_enabled_ui(playing_something, |ui| {
            if small_button(
                ui,
                l.previous,
                icon::PREVIOUS,
                theme().text,
                "Anterior",
                false,
            ) {
                self.player.previous();
            }
            if small_button(ui, l.next, icon::NEXT, theme().text, "Próxima", false) {
                self.player.next();
            }
        });
        let playing = self.player.is_playing();
        let response = ui.interact(l.play, ui.scope_id().with("mini-play"), Sense::click());
        let grow = if response.hovered() { 1.0 } else { 0.0 };
        let center = l.play.center();
        let painter = ui.painter();
        painter.circle_filled(center, l.play.width() / 2.0 - 1.0 + grow, theme().text);
        let symbol = if playing { icon::PAUSE } else { icon::PLAY };
        let font = glyph(l.play.width() * 0.4);
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            symbol,
            font,
            theme().side,
        );
        focus_ring(
            ui,
            &response,
            l.play.expand(2.0),
            l.play.width() / 2.0 + 2.0,
        );
        let label = if playing { "Pausar" } else { "Tocar" };
        if as_button(ui, response, label)
            .on_hover_text(label)
            .clicked()
        {
            self.player.toggle();
        }
    }

    /// The position in the track, as in the player bar: it seeks where it is let go.
    fn mini_seek(&mut self, ui: &mut Ui, rect: Rect, total: f64) {
        let builder = egui::UiBuilder::new().max_rect(rect).id_salt("mini-seek");
        let mut ui = ui.new_child(builder);
        ui.add_enabled_ui(total > 0.0, |ui| {
            let at = match self.mini.seeking {
                Some(s) => s as f64 * total,
                None => self.player.position(),
            };
            let (value, step) = if total > 0.0 {
                ((at / total) as f32, (5.0 / total) as f32)
            } else {
                (0.0, 0.0)
            };
            let label = "Posição na faixa";
            let (response, moved) = slider(ui, rect.width(), value, step, label);
            if let Some(v) = moved {
                self.mini.seeking = Some(v);
            }
            let typed = moved.is_some() && !response.is_pointer_button_down_on();
            if (response.drag_stopped() || response.clicked() || typed)
                && let Some(v) = self.mini.seeking.take()
            {
                self.player.seek(v as f64 * total);
            }
            let pointer = ui.ctx().pointer_latest_pos();
            if let Some(p) = pointer.filter(|_| response.hovered() && total > 0.0) {
                let v = slider_value(response.rect, p.x);
                slider_note(ui, &response, v, clock(v as f64 * total));
            }
        });
    }
}

/// A round icon button; over the cover it has a disc behind it, so that it shows on any picture.
fn small_button(
    ui: &mut Ui,
    rect: Rect,
    symbol: &str,
    ink: Color32,
    label: &str,
    over_cover: bool,
) -> bool {
    if over_cover {
        let disc = theme().side.gamma_multiply(0.8);
        ui.painter()
            .circle_filled(rect.center(), rect.width() / 2.0, disc);
    }
    let response = ui.interact(rect, ui.scope_id().with(("mini", label)), Sense::click());
    paint_icon_button(ui, rect, &response, symbol, rect.width() * 0.45, ink);
    as_button(ui, response, label)
        .on_hover_text(label)
        .clicked()
}

/// From clear at the top to `color` a little lower, and `color` from there down.
fn paint_shade(painter: &egui::Painter, rect: Rect, color: Color32) {
    let fade = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 64.0));
    let mut mesh = Mesh::default();
    mesh.colored_vertex(fade.left_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(fade.right_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(fade.left_bottom(), color);
    mesh.colored_vertex(fade.right_bottom(), color);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    painter.add(mesh);
    painter.rect_filled(Rect::from_min_max(fade.left_bottom(), rect.max), 0.0, color);
}

/// Windows 11 gives a window without a frame square corners unless asked; older ones ignore it.
fn round_corners(frame: &eframe::Frame, round: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let Ok(RawWindowHandle::Win32(handle)) = frame.window_handle().map(|h| h.as_raw()) else {
        return;
    };
    let preference = if round { DWMWCP_ROUND } else { DWMWCP_DEFAULT };
    let window = handle.hwnd.get() as *mut std::ffi::c_void;
    // SAFETY: the handle is of the app's own window, alive while it draws; the attribute takes a
    // DWM_WINDOW_CORNER_PREFERENCE, of the size given.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const preference).cast(),
            4,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(size: Vec2) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), size)
    }

    fn controls(l: &Layout) -> [Rect; 6] {
        [l.previous, l.play, l.next, l.progress, l.grow, l.full]
    }

    #[test]
    fn the_compact_player_fits_without_overlaps() {
        let w = window(COMPACT);
        let l = layout(w);
        assert!(!l.expanded);
        assert_eq!(
            l.cover,
            Rect::from_min_size(pos2(12.0, 12.0), Vec2::splat(72.0))
        );
        let all = controls(&l);
        for (i, a) in all.iter().enumerate() {
            assert!(w.contains_rect(*a), "{a:?}");
            assert!(!a.intersects(l.grip) && !a.intersects(l.cover));
            for b in &all[i + 1..] {
                assert!(!a.intersects(*b), "{a:?} {b:?}");
            }
        }
        // The names leave room for the two window buttons, and the position has some width.
        assert!(l.title.right() < l.grow.left() && l.artist.top() >= l.title.bottom());
        assert!(l.artist.bottom() < l.play.top());
        assert!(l.progress.width() >= 100.0);
    }

    #[test]
    fn a_taller_window_shows_the_cover_big() {
        assert!(!layout(window(vec2(320.0, TALL - 1.0))).expanded);
        for height in [TALL, EXPANDED.y, 480.0] {
            let w = window(vec2(320.0, height));
            let l = layout(w);
            assert!(l.expanded);
            assert!(l.cover.contains_rect(w), "the cover fills the window");
            let shade = l.shade.unwrap();
            for c in controls(&l).iter().take(4).chain([&l.title, &l.artist]) {
                assert!(shade.contains_rect(*c), "{c:?} is on the shade");
                assert!(!c.intersects(l.grip));
            }
            assert!(!l.full.intersects(l.grow) && l.full.top() >= 0.0);
            assert!(l.full.bottom() < l.title.top());
        }
    }

    #[test]
    fn the_mini_player_is_above_the_others_without_a_frame() {
        let normal = Place {
            size: [1000.0, 700.0],
            position: Some([200, 100]),
            maximized: true,
        };
        let mini = MiniPlace {
            position: Some([3000, 30]),
            expanded: false,
        };
        let commands = enter(&normal, &mini, mini.position, 1.5);
        assert_eq!(
            commands,
            [
                ViewportCommand::Maximized(false),
                ViewportCommand::Decorations(false),
                ViewportCommand::MinInnerSize(COMPACT),
                ViewportCommand::InnerSize(COMPACT),
                ViewportCommand::OuterPosition(pos2(2000.0, 20.0)),
                ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop),
            ]
        );
        // Where it was is gone, so Windows places it; it opens as tall as it was left.
        let tall = MiniPlace {
            expanded: true,
            ..mini
        };
        let commands = enter(&Place::default(), &tall, None, 1.0);
        assert!(commands.contains(&ViewportCommand::InnerSize(EXPANDED)));
        assert!(!commands.iter().any(|c| matches!(
            c,
            ViewportCommand::OuterPosition(_) | ViewportCommand::Maximized(_)
        )));
    }

    #[test]
    fn the_full_window_comes_back_as_it_was() {
        let (scale, zoom) = (1.5, 1.25);
        let ppp = scale * zoom;
        let normal = Place {
            size: [1301.3334, 776.0],
            position: Some([-1913, 37]),
            maximized: false,
        };
        let commands = leave(&normal, true, zoom, ppp);
        assert_eq!(
            commands[..2],
            [
                ViewportCommand::WindowLevel(WindowLevel::Normal),
                ViewportCommand::Decorations(true),
            ]
        );
        // egui multiplies by the pixels per point: the same pixels as before come out.
        let pixels = |v: Vec2| [(v.x * ppp).round(), (v.y * ppp).round()];
        let ViewportCommand::MinInnerSize(least) = commands[2] else {
            panic!("{commands:?}");
        };
        assert_eq!(pixels(least), [SMALLEST[0] * scale, SMALLEST[1] * scale]);
        let ViewportCommand::InnerSize(size) = commands[3] else {
            panic!("{commands:?}");
        };
        assert_eq!(pixels(size), [1952.0, 1164.0]);
        let ViewportCommand::OuterPosition(at) = commands[4] else {
            panic!("{commands:?}");
        };
        assert_eq!(pixels(at.to_vec2()), [-1913.0, 37.0]);
        assert_eq!(commands.len(), 5);

        // Maximized, it is put back in its place first, so it maximizes on that monitor.
        let maximized = Place {
            maximized: true,
            ..normal
        };
        let commands = leave(&maximized, true, 1.0, 1.0);
        assert_eq!(commands.last(), Some(&ViewportCommand::Maximized(true)));
        assert!(matches!(commands[4], ViewportCommand::OuterPosition(_)));
        // A monitor that is gone: Windows chooses where.
        let commands = leave(&normal, false, 1.0, 1.0);
        assert!(
            !commands
                .iter()
                .any(|c| matches!(c, ViewportCommand::OuterPosition(_)))
        );
    }

    #[test]
    fn settings_without_a_mini_player_still_load() {
        let old: crate::store::Settings = serde_json::from_str(r#"{"zoom":1.0}"#).unwrap();
        assert_eq!(old.mini, MiniPlace::default());
    }
}
