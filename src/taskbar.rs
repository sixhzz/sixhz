//! Previous, play/pause and next under the window's preview on the taskbar.

use eframe::egui::Context;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{THBN_CLICKED, THUMBBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, WM_COMMAND};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Previous,
    Toggle,
    Next,
}

const BUTTONS: [Button; 3] = [Button::Previous, Button::Toggle, Button::Next];

impl Button {
    fn id(self) -> u32 {
        self as u32 + 1
    }
}

pub enum Event {
    Pressed(Button),
    /// Explorer made the taskbar button, at the start or after it restarted.
    Created,
}

/// A click on a button arrives as WM_COMMAND, with THBN_CLICKED above the button's id.
pub fn decode(wparam: usize) -> Option<Button> {
    if (wparam >> 16) & 0xFFFF != THBN_CLICKED as usize {
        return None;
    }
    let id = (wparam & 0xFFFF) as u32;
    BUTTONS.into_iter().find(|b| b.id() == id)
}

#[derive(Clone, Copy)]
enum Glyph {
    Previous,
    Play,
    Pause,
    Next,
}

fn in_triangle((x, y): (f32, f32), [a, b, c]: [(f32, f32); 3]) -> bool {
    let side = |p: (f32, f32), q: (f32, f32)| (q.0 - p.0) * (y - p.1) - (q.1 - p.1) * (x - p.0);
    let (d1, d2, d3) = (side(a, b), side(b, c), side(c, a));
    (d1 >= 0.0 && d2 >= 0.0 && d3 >= 0.0) || (d1 <= 0.0 && d2 <= 0.0 && d3 <= 0.0)
}

fn in_rect((x, y): (f32, f32), x0: f32, x1: f32) -> bool {
    (x0..=x1).contains(&x) && (0.18..=0.82).contains(&y)
}

/// Whether a point of the unit square is inside the glyph, drawn like the app's own buttons.
fn covers(glyph: Glyph, p: (f32, f32)) -> bool {
    let skip = |p: (f32, f32)| {
        in_triangle(p, [(0.18, 0.18), (0.18, 0.82), (0.66, 0.5)]) || in_rect(p, 0.7, 0.82)
    };
    match glyph {
        Glyph::Play => in_triangle(p, [(0.26, 0.15), (0.26, 0.85), (0.84, 0.5)]),
        Glyph::Pause => in_rect(p, 0.24, 0.42) || in_rect(p, 0.58, 0.76),
        Glyph::Next => skip(p),
        Glyph::Previous => skip((1.0 - p.0, p.1)),
    }
}

/// White pixels in BGRA order, with the edges smoothed by 4x4 samples per pixel.
fn rasterise(glyph: Glyph, size: usize) -> Vec<u32> {
    let pixel = |i: usize| {
        let (px, py) = ((i % size) as f32, (i / size) as f32);
        let hits = (0..16)
            .filter(|s| {
                let x = (px + (s % 4) as f32 * 0.25 + 0.125) / size as f32;
                let y = (py + (s / 4) as f32 * 0.25 + 0.125) / size as f32;
                covers(glyph, (x, y))
            })
            .count() as u32;
        (hits * 255 / 16) << 24 | 0x00FF_FFFF
    };
    (0..size * size).map(pixel).collect()
}

/// The icon size for the window's screen: 16 pixels at 100%.
fn icon_size(dpi: u32) -> usize {
    match dpi {
        0..=110 => 16,
        111..=134 => 20,
        135..=168 => 24,
        _ => 32,
    }
}

fn make_icon(glyph: Glyph, size: usize) -> HICON {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let pixels = rasterise(glyph, size);
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size as i32,
        biHeight: -(size as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..unsafe { std::mem::zeroed() }
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a top-down 32-bit bitmap; `bits` receives its memory.
    let color = unsafe {
        CreateDIBSection(
            std::ptr::null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        )
    };
    if color.is_null() || bits.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the section holds exactly size * size 32-bit pixels.
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len()) };
    // SAFETY: a 1-bit mask, all zeros: the alpha channel decides what shows.
    let mask = unsafe { CreateBitmap(size as i32, size as i32, 1, 1, std::ptr::null()) };
    let icon_info = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    // SAFETY: both bitmaps are valid; the icon copies them, so they are freed right after.
    unsafe {
        let icon = CreateIconIndirect(&icon_info);
        DeleteObject(mask);
        DeleteObject(color);
        icon
    }
}

/// ITaskbarList3, as far as the thumbnail buttons.
#[repr(C)]
struct TaskbarVtbl {
    _query_interface: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    hr_init: unsafe extern "system" fn(*mut c_void) -> i32,
    _taskbar_list: [usize; 4],
    _taskbar_list2: usize,
    _progress_and_tabs: [usize; 6],
    add_buttons: unsafe extern "system" fn(*mut c_void, HWND, u32, *const THUMBBUTTON) -> i32,
    update_buttons: unsafe extern "system" fn(*mut c_void, HWND, u32, *const THUMBBUTTON) -> i32,
}

struct TaskbarList(*mut *const TaskbarVtbl);

impl TaskbarList {
    fn create() -> Option<TaskbarList> {
        use windows_sys::Win32::System::Com::*;
        use windows_sys::core::GUID;
        const CLSID: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
        const IID: GUID = GUID::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);
        // winit has already called OleInitialize on this thread for drag and drop, so this only
        // counts up (S_FALSE). RPC_E_CHANGED_MODE means COM is ready in another mode: still usable.
        // SAFETY: plain call; the count is never taken back, COM lives as long as the window.
        let _ = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        let mut object: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid GUIDs and out pointer.
        let hr = unsafe {
            CoCreateInstance(
                &CLSID,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID,
                &mut object,
            )
        };
        if hr < 0 || object.is_null() {
            return None;
        }
        let list = TaskbarList(object.cast());
        // SAFETY: `list` is a live ITaskbarList3.
        (unsafe { ((**list.0).hr_init)(list.0.cast()) } >= 0).then_some(list)
    }

    fn add(&self, hwnd: HWND, buttons: &[THUMBBUTTON; 3]) -> bool {
        // SAFETY: a live interface and three initialised buttons.
        unsafe { ((**self.0).add_buttons)(self.0.cast(), hwnd, 3, buttons.as_ptr()) >= 0 }
    }

    fn update(&self, hwnd: HWND, buttons: &[THUMBBUTTON; 3]) -> bool {
        // SAFETY: as in `add`.
        unsafe { ((**self.0).update_buttons)(self.0.cast(), hwnd, 3, buttons.as_ptr()) >= 0 }
    }
}

impl Drop for TaskbarList {
    fn drop(&mut self) {
        // SAFETY: gives back the reference CoCreateInstance handed out.
        unsafe { ((**self.0).release)(self.0.cast()) };
    }
}

/// What the window procedure needs; it only passes messages on.
struct Hook {
    created: u32,
    events: Sender<Event>,
    ctx: Context,
}

impl Hook {
    fn event(&self, msg: u32, wparam: WPARAM) -> Option<Event> {
        if msg == self.created {
            return Some(Event::Created);
        }
        (msg == WM_COMMAND).then(|| decode(wparam).map(Event::Pressed))?
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    // SAFETY: `data` is the boxed Hook, freed only after the subclass is removed.
    let hook = unsafe { &*(data as *const Hook) };
    if let Some(event) = hook.event(msg, wparam) {
        let pressed = matches!(event, Event::Pressed(_));
        let _ = hook.events.send(event);
        hook.ctx.request_repaint();
        if pressed {
            return 0;
        }
    }
    // SAFETY: hands every message on, unchanged.
    unsafe { windows_sys::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wparam, lparam) }
}

struct Native {
    hwnd: HWND,
    list: TaskbarList,
    _hook: Box<Hook>,
    icons: [HICON; 4],
    added: bool,
}

impl Native {
    fn new(cc: &eframe::CreationContext<'_>, events: Sender<Event>) -> Option<Native> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::Shell::SetWindowSubclass;
        use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
        let RawWindowHandle::Win32(handle) = cc.window_handle().ok()?.as_raw() else {
            return None;
        };
        let hwnd: HWND = handle.hwnd.get() as HWND;
        let list = TaskbarList::create()?;
        let name: Vec<u16> = "TaskbarButtonCreated\0".encode_utf16().collect();
        // SAFETY: a null-terminated name.
        let created = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        let hook = Box::new(Hook {
            created,
            events,
            ctx: cc.egui_ctx.clone(),
        });
        // SAFETY: the window belongs to this thread; the Hook outlives the subclass (see Drop).
        let ok = unsafe {
            SetWindowSubclass(hwnd, Some(window_proc), 1, &*hook as *const Hook as usize)
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: a window of this process.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        let size = icon_size(dpi);
        let icons =
            [Glyph::Previous, Glyph::Play, Glyph::Pause, Glyph::Next].map(|g| make_icon(g, size));
        Some(Native {
            hwnd,
            list,
            _hook: hook,
            icons,
            added: false,
        })
    }

    fn buttons(&self, playing: bool, queue: bool) -> [THUMBBUTTON; 3] {
        use windows_sys::Win32::UI::Shell::*;
        BUTTONS.map(|b| {
            let (icon, tip, enabled) = match b {
                Button::Previous => (self.icons[0], "Anterior", queue),
                Button::Toggle if playing => (self.icons[2], "Pausar", true),
                Button::Toggle => (self.icons[1], "Tocar", true),
                Button::Next => (self.icons[3], "Próxima", queue),
            };
            let mut sz_tip = [0u16; 260];
            for (d, s) in sz_tip.iter_mut().zip(tip.encode_utf16()) {
                *d = s;
            }
            THUMBBUTTON {
                dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
                iId: b.id(),
                iBitmap: 0,
                hIcon: icon,
                szTip: sz_tip,
                dwFlags: if enabled { THBF_ENABLED } else { THBF_DISABLED },
            }
        })
    }

    fn show(&mut self, playing: bool, queue: bool) -> bool {
        let buttons = self.buttons(playing, queue);
        if !self.added {
            self.added = self.list.add(self.hwnd, &buttons);
            return self.added;
        }
        self.list.update(self.hwnd, &buttons)
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::Shell::RemoveWindowSubclass;
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;
        // SAFETY: removes the subclass before `hook` is freed; the icons are ours.
        unsafe {
            RemoveWindowSubclass(self.hwnd, Some(window_proc), 1);
            for icon in self.icons {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
        }
    }
}

/// The buttons, and the clicks on them, read on the UI thread.
pub struct Taskbar {
    events: Receiver<Event>,
    sender: Sender<Event>,
    native: Option<Native>,
    shown: Option<(bool, bool)>,
}

impl Taskbar {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Taskbar {
        let mut taskbar = Taskbar::detached();
        taskbar.native = Native::new(cc, taskbar.sender.clone());
        taskbar
    }

    /// Without a window, as in the tests.
    pub fn detached() -> Taskbar {
        let (sender, events) = mpsc::channel();
        Taskbar {
            events,
            sender,
            native: None,
            shown: None,
        }
    }

    #[cfg(test)]
    pub fn sender(&self) -> Sender<Event> {
        self.sender.clone()
    }

    /// The buttons clicked since the last call.
    pub fn pressed(&mut self) -> Vec<Button> {
        let mut pressed = Vec::new();
        for event in self.events.try_iter() {
            match event {
                Event::Pressed(b) => pressed.push(b),
                // A new taskbar button has none of ours yet.
                Event::Created => {
                    self.shown = None;
                    if let Some(n) = &mut self.native {
                        n.added = false;
                    }
                }
            }
        }
        pressed
    }

    /// Changes the buttons only when what they show changes.
    pub fn show(&mut self, playing: bool, queue: bool) {
        let Some(native) = &mut self.native else {
            return;
        };
        if self.shown == Some((playing, queue)) {
            return;
        }
        if native.show(playing, queue) {
            self.shown = Some((playing, queue));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLYPHS: [Glyph; 4] = [Glyph::Previous, Glyph::Play, Glyph::Pause, Glyph::Next];

    fn alpha(p: u32) -> u32 {
        p >> 24
    }

    #[test]
    fn icons_have_one_pixel_per_point_for_every_size() {
        for size in [16, 20, 24, 32] {
            for g in GLYPHS {
                assert_eq!(rasterise(g, size).len(), size * size);
            }
        }
    }

    #[test]
    fn icons_are_white_with_solid_and_smoothed_pixels() {
        for g in GLYPHS {
            let pixels = rasterise(g, 24);
            assert!(pixels.iter().all(|p| p & 0x00FF_FFFF == 0x00FF_FFFF));
            assert!(pixels.iter().any(|&p| alpha(p) == 255));
            assert!(pixels.iter().any(|&p| (1..255).contains(&alpha(p))));
        }
    }

    #[test]
    fn glyphs_keep_clear_of_the_edges() {
        let size = 20;
        for g in GLYPHS {
            let pixels = rasterise(g, size);
            for (i, &p) in pixels.iter().enumerate() {
                let (x, y) = (i % size, i / size);
                if x < 2 || y < 2 || x >= size - 2 || y >= size - 2 {
                    assert_eq!(alpha(p), 0, "pixel {x},{y}");
                }
            }
        }
    }

    #[test]
    fn previous_is_next_mirrored() {
        let size = 16;
        let (previous, next) = (
            rasterise(Glyph::Previous, size),
            rasterise(Glyph::Next, size),
        );
        for y in 0..size {
            for x in 0..size {
                assert_eq!(previous[y * size + x], next[y * size + size - 1 - x]);
            }
        }
    }

    #[test]
    fn larger_screens_get_larger_icons() {
        assert_eq!(icon_size(96), 16);
        assert_eq!(icon_size(120), 20);
        assert_eq!(icon_size(144), 24);
        assert_eq!(icon_size(192), 32);
    }

    #[test]
    fn clicks_are_read_from_the_command_message() {
        let click = |id: usize| (THBN_CLICKED as usize) << 16 | id;
        assert_eq!(decode(click(1)), Some(Button::Previous));
        assert_eq!(decode(click(2)), Some(Button::Toggle));
        assert_eq!(decode(click(3)), Some(Button::Next));
        assert_eq!(decode(click(4)), None);
        assert_eq!(decode(2), None, "a menu command is not a click");
    }
}
