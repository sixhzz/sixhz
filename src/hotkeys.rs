//! Keys that control the music while another window, such as a game, is in front. Windows gives
//! each combination to one program, so they are only taken while they are wanted. Only in the
//! advanced mode.

use crate::app::App;
use crate::widgets::*;
use eframe::egui::{Context, Event, Grid, Key, Label, Modifiers, RichText, Ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Toggle,
    Next,
    Previous,
    Louder,
    Softer,
    Mute,
}

/// Each with its name in the settings file, the one on the screen and its usual keys.
const ORDERS: [(Order, &str, &str, &str); 6] = [
    (Order::Toggle, "toggle", "Tocar ou pausar", "Ctrl+Alt+P"),
    (Order::Next, "next", "Próxima faixa", "Ctrl+Alt+Right"),
    (
        Order::Previous,
        "previous",
        "Faixa anterior",
        "Ctrl+Alt+Left",
    ),
    (Order::Louder, "louder", "Aumentar o volume", "Ctrl+Alt+Up"),
    (
        Order::Softer,
        "softer",
        "Diminuir o volume",
        "Ctrl+Alt+Down",
    ),
    (Order::Mute, "mute", "Tirar ou devolver o som", "Ctrl+Alt+M"),
];

/// What the listener chose. A name that is missing has its usual keys, and an empty text none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub on: bool,
    pub keys: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Combo {
    ctrl: bool,
    alt: bool,
    shift: bool,
    key: Key,
}

/// The number Windows has for a key, for those that make sense here.
fn code(key: Key) -> Option<u32> {
    let name = key.name().as_bytes();
    if let [c @ (b'A'..=b'Z' | b'0'..=b'9')] = name {
        return Some(u32::from(*c));
    }
    if let Some(n) = key.name().strip_prefix('F')
        && let Ok(n @ 1..=24) = n.parse::<u32>()
    {
        return Some(0x6F + n);
    }
    Some(match key {
        Key::Space => 0x20,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        Key::End => 0x23,
        Key::Home => 0x24,
        Key::ArrowLeft => 0x25,
        Key::ArrowUp => 0x26,
        Key::ArrowRight => 0x27,
        Key::ArrowDown => 0x28,
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        _ => return None,
    })
}

impl Combo {
    /// Alone, only the F keys: any other would no longer write in the other programs. Windows
    /// keeps F12 for itself.
    fn new(modifiers: Modifiers, key: Key) -> Option<Combo> {
        let n = code(key)?;
        let alone = !modifiers.ctrl && !modifiers.alt;
        let function = (0x70..=0x87).contains(&n);
        if (alone && !function) || n == 0x7B {
            return None;
        }
        Some(Combo {
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            key,
        })
    }

    fn parse(text: &str) -> Option<Combo> {
        let mut modifiers = Modifiers::NONE;
        let mut parts = text.split('+').collect::<Vec<_>>();
        let key = Key::from_name(parts.pop()?)?;
        for part in parts {
            match part {
                "Ctrl" => modifiers.ctrl = true,
                "Alt" => modifiers.alt = true,
                "Shift" => modifiers.shift = true,
                _ => return None,
            }
        }
        Combo::new(modifiers, key)
    }

    fn write(self, plus: &str, key: &str) -> String {
        let parts = [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
        ];
        let mut all: Vec<&str> = parts.iter().filter(|p| p.0).map(|p| p.1).collect();
        all.push(key);
        all.join(plus)
    }

    fn saved(self) -> String {
        self.write("+", self.key.name())
    }

    /// For the screen.
    fn shown(self) -> String {
        let key = match self.key {
            Key::ArrowLeft => "←",
            Key::ArrowRight => "→",
            Key::ArrowUp => "↑",
            Key::ArrowDown => "↓",
            Key::Space => "Espaço",
            other => other.name(),
        };
        self.write(" + ", key)
    }

    fn modifiers(self) -> u32 {
        let part = |on: bool, flag| if on { flag } else { 0 };
        part(self.ctrl, MOD_CONTROL) | part(self.alt, MOD_ALT) | part(self.shift, MOD_SHIFT)
    }
}

impl Saved {
    fn combo(&self, name: &str) -> Option<Combo> {
        let usual = ORDERS.iter().find(|o| o.1 == name).map_or("", |o| o.3);
        Combo::parse(self.keys.get(name).map_or(usual, |k| k))
    }

    fn all(&self) -> Vec<(Order, Combo)> {
        (ORDERS.iter())
            .filter_map(|o| Some((o.0, self.combo(o.1)?)))
            .collect()
    }

    /// Two orders cannot have the same keys: the one that had them before is left without any.
    fn choose(&mut self, name: &str, combo: Combo) {
        for (_, other, ..) in ORDERS {
            if other != name && self.combo(other) == Some(combo) {
                self.keys.insert(other.into(), String::new());
            }
        }
        self.keys.insert(name.into(), combo.saved());
    }
}

/// The thread Windows tells about the keys, while they are wanted.
struct Ear {
    id: u32,
    thread: Option<JoinHandle<()>>,
    orders: Receiver<Order>,
    /// Those another program already has.
    refused: Vec<Order>,
}

impl Ear {
    fn start(keys: &[(Order, Combo)], wake: impl Fn() + Send + 'static) -> Option<Ear> {
        let keys = keys.to_vec();
        let (ready, begun) = mpsc::channel();
        let (tx, orders) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || {
                let mut refused = Vec::new();
                // SAFETY: plain calls with a message of this frame. Looking at the messages once
                // makes the queue that `Drop` posts to. Without a window, the keys belong to this
                // thread, which also gives them back.
                unsafe {
                    let mut message: MSG = std::mem::zeroed();
                    PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    for (i, (order, combo)) in (0..).zip(&keys) {
                        // Only the volume goes on while the keys are held.
                        let held = matches!(order, Order::Louder | Order::Softer);
                        let repeat = if held { 0 } else { MOD_NOREPEAT };
                        let key = code(combo.key).unwrap_or(0);
                        let flags = combo.modifiers() | repeat;
                        if RegisterHotKey(std::ptr::null_mut(), i, flags, key) == 0 {
                            refused.push(*order);
                        }
                    }
                    let _ = ready.send((GetCurrentThreadId(), refused));
                    while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                        if message.message == WM_HOTKEY
                            && let Some((order, _)) = keys.get(message.wParam)
                        {
                            let _ = tx.send(*order);
                            wake();
                        }
                    }
                    for (i, _) in (0..).zip(&keys) {
                        UnregisterHotKey(std::ptr::null_mut(), i);
                    }
                }
            })
            .ok()?;
        let (id, refused) = begun.recv().ok()?;
        Some(Ear {
            id,
            thread: Some(thread),
            orders,
            refused,
        })
    }
}

impl Drop for Ear {
    /// Waits for it, so that the same keys can be taken again right after.
    fn drop(&mut self) {
        // SAFETY: a plain call; the thread is there until it gets this.
        let told = unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) } != 0;
        if let Some(thread) = self.thread.take().filter(|_| told) {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub struct Hotkeys {
    ear: Option<Ear>,
    /// What the ear was started with.
    keys: Vec<(Order, Combo)>,
    /// The order whose new keys are waited for, and what was wrong with the last ones.
    waiting: Option<&'static str>,
    wrong: bool,
}

/// Takes and gives back the keys, and does what they ask, also while the window is minimized.
pub fn tick(app: &mut App, ctx: &Context) {
    if app.view != crate::app::View::Settings {
        app.hotkeys.waiting = None;
    }
    let saved = &app.settings.hotkeys;
    // While new ones are chosen, those of now would never get to the window.
    let wanted = saved.on && !app.settings.basic && app.hotkeys.waiting.is_none();
    let keys = if wanted { saved.all() } else { Vec::new() };
    if keys != app.hotkeys.keys {
        app.hotkeys.ear = None;
        // The tests must not take keys from the programs of whoever runs them.
        if !keys.is_empty() && !cfg!(test) {
            let wake = ctx.clone();
            app.hotkeys.ear = Ear::start(&keys, move || wake.request_repaint());
        }
        app.hotkeys.keys = keys;
    }
    let orders: Vec<Order> = (app.hotkeys.ear.iter())
        .flat_map(|e| e.orders.try_iter())
        .collect();
    for order in orders {
        app.obey(order);
    }
}

/// True while the next keys pressed are the new ones of an order: they do nothing else.
pub fn capture(app: &mut App, ctx: &Context) -> bool {
    let Some(name) = app.hotkeys.waiting else {
        return false;
    };
    let pressed = ctx.input_mut(|i| {
        let press = |e: &Event| match e {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => Some((*modifiers, *key)),
            _ => None,
        };
        let first = i.events.iter().find_map(press);
        i.events.retain(|e| !matches!(e, Event::Key { .. }));
        first
    });
    match pressed {
        None => {}
        Some((_, Key::Escape)) => app.hotkeys.waiting = None,
        Some((modifiers, key)) => match Combo::new(modifiers, key) {
            Some(combo) => {
                app.settings.hotkeys.choose(name, combo);
                app.hotkeys.waiting = None;
                app.changed();
            }
            None => app.hotkeys.wrong = true,
        },
    }
    true
}

/// The keys of each order, in "Atalhos".
pub fn settings(app: &mut App, ui: &mut Ui) {
    topic(ui, "Atalhos globais");
    let mut on = app.settings.hotkeys.on;
    let name = "Controlar a música com qualquer programa aberto";
    if ui.checkbox(&mut on, name).clicked() {
        app.settings.hotkeys.on = on;
        app.hotkeys.waiting = None;
        app.changed();
    }
    let text = "Valem dentro de um jogo ou com o sixhz minimizado. Enquanto estão ligados, os \
                outros programas não recebem essas teclas.";
    ui.add(Label::new(RichText::new(text).color(theme().muted)).wrap());
    if !on {
        app.hotkeys.waiting = None;
        return;
    }
    ui.add_space(6.0);
    Grid::new("hotkeys").spacing([24.0, 8.0]).show(ui, |ui| {
        for (order, name, label, _) in ORDERS {
            let waiting = app.hotkeys.waiting == Some(name);
            ui.label(RichText::new(label).color(theme().muted));
            let combo = app.settings.hotkeys.combo(name);
            let text = match combo {
                _ if waiting => "Aperte as teclas…".to_string(),
                Some(combo) => combo.shown(),
                None => "Nenhuma".into(),
            };
            let button = crate::pages::chip(ui, waiting, &text);
            if button
                .on_hover_text(format!("Mudar as teclas de “{label}”"))
                .clicked()
            {
                app.hotkeys.waiting = (!waiting).then_some(name);
                app.hotkeys.wrong = false;
            }
            let refused = (app.hotkeys.ear.as_ref()).is_some_and(|e| e.refused.contains(&order));
            ui.horizontal(|ui| {
                let clear = format!("Tirar as teclas de “{label}”");
                if combo.is_some()
                    && icon_button(ui, icon::CLOSE, 10.0, theme().muted, &clear).clicked()
                {
                    let keys = &mut app.settings.hotkeys.keys;
                    keys.insert(name.into(), String::new());
                    app.hotkeys.waiting = None;
                    app.changed();
                }
                if refused {
                    let text = "Outro programa já usa";
                    ui.label(RichText::new(text).color(theme().accent));
                }
            });
            ui.end_row();
        }
    });
    if app.hotkeys.waiting.is_some() {
        let (text, ink) = match app.hotkeys.wrong {
            true => (
                "Use Ctrl ou Alt com uma letra, um número ou uma seta, ou uma tecla de F1 a F11.",
                theme().accent,
            ),
            false => ("Esc cancela.", theme().muted),
        };
        ui.label(RichText::new(text).color(ink));
    }
    if !app.settings.hotkeys.keys.is_empty() {
        ui.add_space(4.0);
        if secondary_button(ui, icon::REFRESH, "Voltar às teclas de fábrica").clicked() {
            app.settings.hotkeys.keys.clear();
            app.changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(text: &str) -> Combo {
        Combo::parse(text).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn the_usual_keys_are_all_good_and_each_order_has_its_own() {
        let all = Saved::default().all();
        assert_eq!(all.len(), ORDERS.len());
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| a.1 != b.1), "{a:?}");
            assert_eq!(combo(&a.1.saved()), a.1);
        }
        assert_eq!(all[1].1.shown(), "Ctrl + Alt + →");
    }

    #[test]
    fn only_keys_that_leave_the_others_working_are_taken() {
        assert!(Combo::parse("P").is_none() && Combo::parse("Shift+P").is_none());
        assert!(Combo::parse("F12").is_none() && Combo::parse("Ctrl+Escape").is_none());
        assert!(Combo::parse("").is_none() && Combo::parse("Win+P").is_none());
        assert_eq!(code(combo("F7").key), Some(0x76));
        assert_eq!(code(combo("Ctrl+K").key), Some(0x4B));
        assert_eq!(code(combo("Alt+5").key), Some(0x35));
        assert_eq!(combo("Ctrl+Shift+Up").modifiers(), MOD_CONTROL | MOD_SHIFT);
    }

    #[test]
    fn keys_taken_from_another_order_leave_it_without_any() {
        let mut saved = Saved::default();
        saved.choose("next", combo("Ctrl+Alt+P"));
        assert_eq!(saved.combo("next"), Some(combo("Ctrl+Alt+P")));
        assert_eq!(saved.combo("toggle"), None);
        assert_eq!(saved.all().len(), ORDERS.len() - 1);
        // What is damaged in the file counts as none.
        saved.keys.insert("mute".into(), "Ctrl+Banana".into());
        assert_eq!(saved.combo("mute"), None);
    }

    /// Takes real keys for a moment, of a kind no keyboard has. Nothing is pressed.
    #[test]
    fn windows_tells_the_thread_and_the_keys_are_given_back() {
        let keys = [
            (Order::Next, combo("Ctrl+Alt+Shift+F23")),
            (Order::Louder, combo("Ctrl+Alt+Shift+F22")),
        ];
        let (tx, woken) = mpsc::channel();
        let wake = move || {
            let _ = tx.send(());
        };
        let ear = Ear::start(&keys, wake.clone()).unwrap();
        assert!(ear.refused.is_empty());
        // The same keys are not given twice.
        let second = Ear::start(&keys, wake.clone()).unwrap();
        assert_eq!(second.refused, [Order::Next, Order::Louder]);
        drop(second);
        // As Windows does when they are pressed.
        // SAFETY: a plain call.
        unsafe { PostThreadMessageW(ear.id, WM_HOTKEY, 1, 0) };
        let wait = std::time::Duration::from_secs(5);
        woken.recv_timeout(wait).unwrap();
        assert_eq!(ear.orders.try_recv(), Ok(Order::Louder));
        drop(ear);
        assert!(Ear::start(&keys, wake).unwrap().refused.is_empty());
    }
}
