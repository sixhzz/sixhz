//! The icons, drawn as shapes: Android has no Segoe icon font, and a font of our own would weigh
//! more than these few lines.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, vec2};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Play,
    Pause,
    Next,
    Previous,
    Shuffle,
    Repeat,
    RepeatOne,
    Library,
    Search,
    Pc,
    Settings,
    Back,
    Down,
    Queue,
    Moon,
    More,
    Close,
    Path,
    Refresh,
    Plus,
    Minus,
    Check,
    Equalizer,
    Speaker,
    Headphones,
    Bluetooth,
    Usb,
    Phone,
    Volume,
    Heart,
    HeartFull,
    Folder,
    Paste,
    Erase,
    /// To drag a row by.
    Grip,
    Star,
    StarFull,
    /// A page of words.
    Lyrics,
    Chart,
    /// A list that makes itself.
    Magic,
    Copies,
    Share,
    People,
}

/// Draws `icon` in a square of `size` around `center`.
pub fn paint(painter: &Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    let s = size / 2.0;
    // Points in a square from -1 to 1.
    let p = |x: f32, y: f32| center + vec2(x, y) * s;
    let line = Stroke::new((size * 0.09).max(1.5), color);
    let segment = |a: Pos2, b: Pos2| painter.line_segment([a, b], line);
    let filled = |points: Vec<Pos2>| {
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    };
    match icon {
        Icon::Play => filled(vec![p(-0.55, -0.8), p(0.8, 0.0), p(-0.55, 0.8)]),
        Icon::Pause => {
            for x in [-0.45, 0.45] {
                let rect = Rect::from_center_size(p(x, 0.0), vec2(0.32, 1.5) * s);
                painter.rect_filled(rect, 0.08 * s, color);
            }
        }
        Icon::Next | Icon::Previous => {
            let d = if icon == Icon::Next { 1.0 } else { -1.0 };
            filled(vec![
                p(-0.65 * d, -0.7),
                p(0.45 * d, 0.0),
                p(-0.65 * d, 0.7),
            ]);
            segment(p(0.62 * d, -0.7), p(0.62 * d, 0.7));
        }
        Icon::Shuffle => {
            segment(p(-0.8, -0.5), p(0.6, 0.5));
            segment(p(-0.8, 0.5), p(0.6, -0.5));
            arrow_head(painter, p(0.8, 0.5), vec2(1.0, 0.0), s, line);
            arrow_head(painter, p(0.8, -0.5), vec2(1.0, 0.0), s, line);
        }
        Icon::Repeat | Icon::RepeatOne => {
            let rect = Rect::from_center_size(center, vec2(1.6, 1.0) * s);
            painter.rect_stroke(rect, 0.3 * s, line, StrokeKind::Middle);
            arrow_head(painter, p(0.2, -0.5), vec2(1.0, 0.0), s, line);
            if icon == Icon::RepeatOne {
                painter.circle_filled(center, 0.22 * s, color);
            }
        }
        Icon::Library => {
            for (i, h) in [0.9f32, 1.5, 1.2, 1.6].iter().enumerate() {
                let x = -0.66 + i as f32 * 0.44;
                let rect = Rect::from_min_max(p(x - 0.12, 0.8 - h), p(x + 0.12, 0.8));
                painter.rect_filled(rect, 0.06 * s, color);
            }
        }
        Icon::Search => {
            painter.circle_stroke(p(-0.15, -0.15), 0.55 * s, line);
            segment(p(0.25, 0.25), p(0.8, 0.8));
        }
        Icon::Pc => {
            let screen = Rect::from_min_max(p(-0.85, -0.7), p(0.85, 0.4));
            painter.rect_stroke(screen, 0.1 * s, line, StrokeKind::Middle);
            segment(p(0.0, 0.4), p(0.0, 0.75));
            segment(p(-0.45, 0.78), p(0.45, 0.78));
        }
        Icon::Settings => {
            painter.circle_stroke(center, 0.5 * s, line);
            painter.circle_filled(center, 0.16 * s, color);
            for i in 0..8 {
                let a = i as f32 * TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                segment(center + d * 0.55 * s, center + d * 0.85 * s);
            }
        }
        Icon::Back => {
            segment(p(-0.75, 0.0), p(0.75, 0.0));
            segment(p(-0.75, 0.0), p(-0.2, -0.55));
            segment(p(-0.75, 0.0), p(-0.2, 0.55));
        }
        Icon::Down => {
            segment(p(-0.7, -0.3), p(0.0, 0.4));
            segment(p(0.0, 0.4), p(0.7, -0.3));
        }
        Icon::Queue => {
            for y in [-0.6, -0.1, 0.4] {
                segment(p(-0.8, y), p(0.3, y));
            }
            filled(vec![p(0.45, 0.15), p(0.9, 0.5), p(0.45, 0.85)]);
        }
        Icon::Moon => {
            let points = (0..=24)
                .map(|i| {
                    let a = (40.0 + i as f32 * 280.0 / 24.0).to_radians();
                    p(0.75 * a.cos(), 0.75 * a.sin())
                })
                .collect();
            painter.add(Shape::line(points, line));
            painter.circle_filled(p(0.35, -0.35), 0.12 * s, color);
        }
        Icon::More => {
            for x in [-0.6, 0.0, 0.6] {
                painter.circle_filled(p(x, 0.0), 0.13 * s, color);
            }
        }
        Icon::Close => {
            segment(p(-0.6, -0.6), p(0.6, 0.6));
            segment(p(-0.6, 0.6), p(0.6, -0.6));
        }
        Icon::Path => {
            let points = (0..=24)
                .map(|i| {
                    let x = -0.85 + i as f32 * 1.7 / 24.0;
                    p(x, 0.5 * (x * 5.0).sin())
                })
                .collect();
            painter.add(Shape::line(points, line));
        }
        Icon::Plus | Icon::Minus => {
            segment(p(-0.7, 0.0), p(0.7, 0.0));
            if icon == Icon::Plus {
                segment(p(0.0, -0.7), p(0.0, 0.7));
            }
        }
        Icon::Check => {
            segment(p(-0.75, 0.05), p(-0.2, 0.6));
            segment(p(-0.2, 0.6), p(0.8, -0.55));
        }
        Icon::Equalizer => {
            for (x, knob) in [(-0.6, 0.3), (0.0, -0.4), (0.6, 0.1)] {
                segment(p(x, -0.85), p(x, 0.85));
                painter.circle_filled(p(x, knob), 0.24 * s, color);
            }
        }
        Icon::Speaker => {
            let case = Rect::from_min_max(p(-0.55, -0.85), p(0.55, 0.85));
            painter.rect_stroke(case, 0.15 * s, line, StrokeKind::Middle);
            painter.circle_stroke(p(0.0, 0.28), 0.3 * s, line);
            painter.circle_filled(p(0.0, -0.45), 0.12 * s, color);
        }
        Icon::Headphones => {
            let points = (0..=20)
                .map(|i| {
                    let a = TAU / 2.0 + i as f32 * TAU / 40.0;
                    p(0.75 * a.cos(), 0.1 + 0.85 * a.sin())
                })
                .collect();
            painter.add(Shape::line(points, line));
            for x in [-0.68, 0.68] {
                let cup = Rect::from_center_size(p(x, 0.42), vec2(0.34, 0.75) * s);
                painter.rect_filled(cup, 0.12 * s, color);
            }
        }
        Icon::Bluetooth => {
            let points = [
                (-0.45, -0.42),
                (0.42, 0.42),
                (0.0, 0.88),
                (0.0, -0.88),
                (0.42, -0.42),
                (-0.45, 0.42),
            ];
            painter.add(Shape::line(points.map(|(x, y)| p(x, y)).into(), line));
        }
        Icon::Usb => {
            let plug = Rect::from_min_max(p(-0.4, -0.2), p(0.4, 0.85));
            painter.rect_stroke(plug, 0.12 * s, line, StrokeKind::Middle);
            let tip = Rect::from_min_max(p(-0.25, -0.85), p(0.25, -0.2));
            painter.rect_stroke(tip, 0.0, line, StrokeKind::Middle);
        }
        Icon::Phone => {
            let case = Rect::from_min_max(p(-0.5, -0.88), p(0.5, 0.88));
            painter.rect_stroke(case, 0.16 * s, line, StrokeKind::Middle);
            segment(p(-0.15, 0.62), p(0.15, 0.62));
        }
        Icon::Volume => {
            let back = Rect::from_min_max(p(-0.85, -0.28), p(-0.4, 0.28));
            painter.rect_filled(back, 0.0, color);
            filled(vec![
                p(-0.5, -0.28),
                p(0.0, -0.7),
                p(0.0, 0.7),
                p(-0.5, 0.28),
            ]);
            for r in [0.4f32, 0.75] {
                let points = (0..=10)
                    .map(|i| {
                        let a = (-50.0 + i as f32 * 10.0).to_radians();
                        p(0.1 + r * a.cos(), r * a.sin())
                    })
                    .collect();
                painter.add(Shape::line(points, line));
            }
        }
        Icon::Folder => {
            let points = [
                (-0.85, 0.7),
                (-0.85, -0.65),
                (-0.25, -0.65),
                (-0.05, -0.35),
                (0.85, -0.35),
                (0.85, 0.7),
            ];
            painter.add(Shape::closed_line(
                points.map(|(x, y)| p(x, y)).into(),
                line,
            ));
        }
        Icon::Erase => {
            let points = [
                (-0.95, 0.0),
                (-0.4, -0.62),
                (0.95, -0.62),
                (0.95, 0.62),
                (-0.4, 0.62),
            ];
            painter.add(Shape::closed_line(
                points.map(|(x, y)| p(x, y)).into(),
                line,
            ));
            segment(p(0.0, -0.26), p(0.52, 0.26));
            segment(p(0.0, 0.26), p(0.52, -0.26));
        }
        Icon::Paste => {
            let board = Rect::from_min_max(p(-0.65, -0.7), p(0.65, 0.88));
            painter.rect_stroke(board, 0.14 * s, line, StrokeKind::Middle);
            let clip = Rect::from_min_max(p(-0.3, -0.92), p(0.3, -0.5));
            painter.rect_filled(clip, 0.1 * s, color);
        }
        Icon::Heart => {
            let points = (0..=36).map(|i| p_heart(&p, i)).collect();
            painter.add(Shape::closed_line(points, line));
        }
        Icon::HeartFull => {
            // Each half is convex on its own.
            filled((0..=18).map(|i| p_heart(&p, i)).collect());
            filled((18..=36).map(|i| p_heart(&p, i)).collect());
        }
        Icon::Grip => {
            for y in [-0.4, 0.0, 0.4] {
                segment(p(-0.7, y), p(0.7, y));
            }
        }
        Icon::Star | Icon::StarFull => {
            // From the top, a tip and then the notch after it.
            let at = |i: usize| {
                let a = (i as f32 * 36.0 - 90.0).to_radians();
                let r = if i.is_multiple_of(2) { 0.95 } else { 0.42 };
                p(r * a.cos(), 0.06 + r * a.sin())
            };
            if icon == Icon::Star {
                painter.add(Shape::closed_line((0..10).map(at).collect(), line));
            } else {
                for i in (0..10).step_by(2) {
                    filled(vec![at((i + 9) % 10), at(i), at(i + 1)]);
                }
                filled((1..10).step_by(2).map(at).collect());
            }
        }
        Icon::Lyrics => {
            for (y, end) in [(-0.6, 0.8), (-0.2, 0.35), (0.2, 0.65), (0.6, 0.05)] {
                segment(p(-0.8, y), p(end, y));
            }
        }
        Icon::Chart => {
            for (x, top) in [(-0.6, 0.1), (0.0, -0.75), (0.6, -0.3)] {
                let rect = Rect::from_min_max(p(x - 0.17, top), p(x + 0.17, 0.8));
                painter.rect_filled(rect, 0.06 * s, color);
            }
        }
        Icon::Share => {
            let (from, up, down) = (p(-0.6, 0.0), p(0.55, -0.6), p(0.55, 0.6));
            segment(from, up);
            segment(from, down);
            for at in [from, up, down] {
                painter.circle_filled(at, 0.26 * s, color);
            }
        }
        Icon::People => {
            for (x, y, r) in [(-0.3, -0.35, 0.34), (0.5, -0.25, 0.26)] {
                painter.circle_stroke(p(x, y), r * s, line);
            }
            let shoulders = |x: f32, y: f32, r: f32, from: f32| {
                let points = (0..=12)
                    .map(|i| {
                        let a = (from + i as f32 * (180.0 - from) / 12.0).to_radians();
                        p(x - r * a.cos(), y - r * a.sin())
                    })
                    .collect();
                painter.add(Shape::line(points, line));
            };
            shoulders(-0.3, 0.8, 0.62, 0.0);
            shoulders(0.45, 0.7, 0.5, 60.0);
        }
        Icon::Copies => {
            let front = Rect::from_min_max(p(-0.8, -0.35), p(0.35, 0.8));
            painter.rect_stroke(front, 0.14 * s, line, StrokeKind::Middle);
            segment(p(-0.35, -0.8), p(0.8, -0.8));
            segment(p(0.8, -0.8), p(0.8, 0.35));
        }
        Icon::Magic => {
            // Two stars of four tips, a large and a small one.
            for (x, y, r) in [(-0.2, 0.15, 0.75), (0.62, -0.6, 0.35)] {
                for (dx, dy) in [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
                    let (w, h) = (dy * 0.22, dx * 0.22);
                    filled(vec![
                        p(x + dx * r, y + dy * r),
                        p(x + w * r, y + h * r),
                        p(x - w * r, y - h * r),
                    ]);
                }
                let middle = Rect::from_center_size(p(x, y), Vec2::splat(0.44 * r * s));
                painter.rect_filled(middle, 0.0, color);
            }
        }
        Icon::Refresh => {
            let points = (0..=24)
                .map(|i| {
                    let a = (-60.0 + i as f32 * 300.0 / 24.0).to_radians();
                    p(0.65 * a.cos(), 0.65 * a.sin())
                })
                .collect();
            painter.add(Shape::line(points, line));
            arrow_head(painter, p(0.33, -0.56), vec2(-0.5, -0.86), s, line);
        }
    }
}

/// A point of a heart, from its notch around and back in 36 steps.
fn p_heart(p: &impl Fn(f32, f32) -> Pos2, i: usize) -> Pos2 {
    let t = i as f32 * TAU / 36.0;
    let x = t.sin().powi(3);
    let y = 13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
    p(0.92 * x, -0.08 - y / 17.0)
}

/// Two short strokes that make the head of an arrow pointing along `towards`.
fn arrow_head(painter: &Painter, tip: Pos2, towards: Vec2, s: f32, line: Stroke) {
    let back = -towards.normalized() * 0.35 * s;
    let side = back.rot90() * 0.8;
    painter.line_segment([tip, tip + back + side], line);
    painter.line_segment([tip, tip + back - side], line);
}
