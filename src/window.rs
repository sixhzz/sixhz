//! Where the window was, so that the app opens there again.

use eframe::CreationContext;
use eframe::egui::{Rect, pos2, vec2};
use serde::{Deserialize, Serialize};

pub const USUAL: [f32; 2] = [1240.0, 800.0];
pub const SMALLEST: [f32; 2] = [820.0, 640.0];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// Of the content, without the scale of the monitor and without the app's own zoom.
    pub size: [f32; 2],
    /// Of the frame, in pixels: the only unit that monitors with different scales share.
    pub position: Option<[i32; 2]>,
    pub maximized: bool,
}

impl Default for Place {
    fn default() -> Self {
        Place {
            size: USUAL,
            position: None,
            maximized: false,
        }
    }
}

impl Place {
    /// The place to remember now. While minimized or maximized, where it goes back to is kept.
    pub fn follow(self, frame: &eframe::Frame) -> Place {
        let Some(window) = frame.winit_window() else {
            return self;
        };
        if window.is_minimized() == Some(true) {
            return self;
        }
        if window.is_maximized() {
            return Place {
                maximized: true,
                ..self
            };
        }
        let size = window.inner_size().to_logical::<f32>(window.scale_factor());
        Place {
            size: [size.width, size.height],
            position: window.outer_position().ok().map(|p| [p.x, p.y]),
            maximized: false,
        }
    }

    /// Call while the window is still hidden, before its first frame.
    pub fn restore(&self, cc: &CreationContext<'_>) {
        let Some(window) = cc.winit_window() else {
            return;
        };
        let monitors = window
            .available_monitors()
            .map(|m| monitor(m.position().into(), m.size().into(), m.scale_factor()));
        if let (Some([x, y]), Ok(mut at)) = (self.position, window.outer_position())
            && self.is_reachable(monitors)
        {
            // Before the size, because the other monitor can have another scale.
            (at.x, at.y) = (x, y);
            window.set_outer_position(at);
        }
        let room = window.current_monitor().map(|m| {
            let room = m.size().to_logical::<f32>(m.scale_factor());
            [room.width, room.height]
        });
        let [width, height] = fit(self.size, room);
        let scale = window.scale_factor() as f32;
        let mut size = window.inner_size();
        size.width = (width * scale).round() as u32;
        size.height = (height * scale).round() as u32;
        let _ = window.request_inner_size(size);
        if self.maximized {
            unseen(cc, || window.set_maximized(true));
        }
    }
    /// Whether [`Self::is_reachable`] on the monitors there are now; never without a window.
    pub fn is_on_a_monitor(&self, frame: &eframe::Frame) -> bool {
        frame.winit_window().is_some_and(|window| {
            self.is_reachable(
                window
                    .available_monitors()
                    .map(|m| monitor(m.position().into(), m.size().into(), m.scale_factor())),
            )
        })
    }

    /// Whether the middle of the title bar is on a monitor, so that the window can be moved.
    fn is_reachable(&self, mut monitors: impl Iterator<Item = (Rect, f32)>) -> bool {
        self.position.is_some_and(|[x, y]| {
            let bar = vec2(self.size[0] / 2.0, 16.0);
            monitors.any(|(area, scale)| area.contains(pos2(x as f32, y as f32) + bar * scale))
        })
    }
}

/// The area of a monitor in pixels, with its scale.
fn monitor((x, y): (i32, i32), (width, height): (u32, u32), scale: f64) -> (Rect, f32) {
    let area = Rect::from_min_size(pos2(x as f32, y as f32), vec2(width as f32, height as f32));
    (area, scale as f32)
}

/// Between the smallest size the app allows and the size of the monitor.
fn fit(size: [f32; 2], room: Option<[f32; 2]>) -> [f32; 2] {
    let room = room.unwrap_or([f32::INFINITY; 2]);
    let size = [0, 1].map(|i| {
        if size[i].is_finite() {
            size[i]
        } else {
            USUAL[i]
        }
    });
    [0, 1].map(|i| size[i].min(room[i]).max(SMALLEST[i]))
}

/// Windows shows a window while it maximizes it, so it is cloaked meanwhile, as egui does too.
fn unseen(cc: &CreationContext<'_>, change: impl FnOnce()) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let Ok(RawWindowHandle::Win32(handle)) = cc.window_handle().map(|h| h.as_raw()) else {
        return change();
    };
    let window = handle.hwnd.get() as *mut std::ffi::c_void;
    let cloak = |on: i32| {
        // SAFETY: the handle is of the app's own window, which is alive during the creation of the
        // app, and DWMWA_CLOAK takes a BOOL, of the size given.
        unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK as u32, (&raw const on).cast(), 4) }
    };
    let cloaked = cloak(1) >= 0;
    change();
    if cloaked {
        cloak(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_only_put_where_it_can_be_reached() {
        let main = (
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
            1.0,
        );
        let left = (
            Rect::from_min_size(pos2(-2880.0, 0.0), vec2(2880.0, 1620.0)),
            1.5,
        );
        let at = |x, y| Place {
            position: Some([x, y]),
            ..Default::default()
        };
        let both = || [main, left].into_iter();
        assert!(at(100, 50).is_reachable(both()));
        // Snapped to the side, the invisible border is off the screen.
        assert!(at(-8, 0).is_reachable([main].into_iter()));
        assert!(at(-2800, 40).is_reachable(both()));
        // The second monitor is gone.
        assert!(!at(-2800, 40).is_reachable([main].into_iter()));
        // Where Windows keeps minimized windows.
        assert!(!at(-32_000, -32_000).is_reachable(both()));
        assert!(!at(100, 1075).is_reachable(both()));
        assert!(!Place::default().is_reachable(both()));
    }

    #[test]
    fn a_saved_size_fits_the_monitor_and_the_app() {
        let room = Some([1536.0, 864.0]);
        assert_eq!(fit([1000.0, 700.0], room), [1000.0, 700.0]);
        assert_eq!(fit([3000.0, 300.0], room), [1536.0, SMALLEST[1]]);
        assert_eq!(fit([f32::NAN, 700.0], None), [USUAL[0], 700.0]);
    }
    #[test]
    fn settings_from_before_still_load() {
        let old: crate::store::Settings = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert_eq!((old.window, old.zoom), (Place::default(), 1.0));
    }
}
