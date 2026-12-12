//! The colour themes. Everything on screen takes its colours from [`theme`].

use eframe::egui::Color32;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct Theme {
    /// Saved in the settings, so it never changes.
    pub id: &'static str,
    pub name: &'static str,
    pub light: bool,
    pub bg: Color32,
    /// The menu, the player bar and the queue.
    pub side: Color32,
    pub surface: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    /// High resolution, and the second colour of the logo.
    pub gold: Color32,
    /// What is written on `accent` and on `gold`.
    pub on_accent: Color32,
    /// Two more backgrounds for the recap, and what is written on them.
    pub cards: [Color32; 2],
    pub on_card: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// The first one is the default.
pub static THEMES: [Theme; 8] = [
    Theme {
        id: "sixhz",
        name: "Original",
        light: false,
        bg: rgb(0x131B1E),
        side: rgb(0x0D1316),
        surface: rgb(0x1D282C),
        hover: rgb(0x27353A),
        line: rgb(0x2B3A40),
        text: rgb(0xEEE9DD),
        muted: rgb(0x9BAAAB),
        accent: rgb(0xF08A5D),
        gold: rgb(0xDDBA74),
        on_accent: rgb(0x0D1316),
        cards: [rgb(0x17454A), rgb(0x4B2738)],
        on_card: rgb(0xEEE9DD),
    },
    Theme {
        id: "black",
        name: "Preto",
        light: false,
        bg: rgb(0x000000),
        side: rgb(0x0B0B0B),
        surface: rgb(0x181818),
        hover: rgb(0x252525),
        line: rgb(0x2E2E2E),
        text: rgb(0xF2F2F2),
        muted: rgb(0xA3A3A3),
        accent: rgb(0xC6F432),
        gold: rgb(0xF2CF63),
        on_accent: rgb(0x0B0B0B),
        cards: [rgb(0x2B3A0C), rgb(0x2A2A2A)],
        on_card: rgb(0xF2F2F2),
    },
    // Nothing large is lit: on an OLED screen a black pixel is off.
    Theme {
        id: "oled",
        name: "OLED",
        light: false,
        bg: rgb(0x000000),
        side: rgb(0x000000),
        surface: rgb(0x101010),
        hover: rgb(0x1D1D1D),
        line: rgb(0x282828),
        text: rgb(0xE2E2E2),
        muted: rgb(0x949494),
        accent: rgb(0x6CAEFF),
        gold: rgb(0xD9B65C),
        on_accent: rgb(0x000000),
        cards: [rgb(0x000000), rgb(0x000000)],
        on_card: rgb(0xE2E2E2),
    },
    Theme {
        id: "neon",
        name: "Neon",
        light: false,
        bg: rgb(0x120E24),
        side: rgb(0x0B0818),
        surface: rgb(0x1F1839),
        hover: rgb(0x2B224D),
        line: rgb(0x352A5C),
        text: rgb(0xF1ECFF),
        muted: rgb(0xA99FCB),
        accent: rgb(0xFF5FB0),
        gold: rgb(0x5CE1E6),
        on_accent: rgb(0x0B0818),
        cards: [rgb(0x3A1D78), rgb(0x0F4A63)],
        on_card: rgb(0xF1ECFF),
    },
    Theme {
        id: "wine",
        name: "Vinho",
        light: false,
        bg: rgb(0x1F1015),
        side: rgb(0x160A0E),
        surface: rgb(0x2E1A21),
        hover: rgb(0x3C242D),
        line: rgb(0x47303A),
        text: rgb(0xF6E9E4),
        muted: rgb(0xBBA0A3),
        accent: rgb(0xF2768A),
        gold: rgb(0xE3B778),
        on_accent: rgb(0x160A0E),
        cards: [rgb(0x6B1F33), rgb(0x3A3352)],
        on_card: rgb(0xF6E9E4),
    },
    Theme {
        id: "forest",
        name: "Floresta",
        light: false,
        bg: rgb(0x111A13),
        side: rgb(0x0B120D),
        surface: rgb(0x1C291E),
        hover: rgb(0x27382A),
        line: rgb(0x314535),
        text: rgb(0xEBF0E0),
        muted: rgb(0x9DB09D),
        accent: rgb(0x8FD16A),
        gold: rgb(0xE6C65C),
        on_accent: rgb(0x0B120D),
        cards: [rgb(0x1F5133), rgb(0x4F4118)],
        on_card: rgb(0xEBF0E0),
    },
    Theme {
        id: "paper",
        name: "Papel",
        light: true,
        bg: rgb(0xF6F0E4),
        side: rgb(0xECE3D2),
        surface: rgb(0xE3D8C3),
        hover: rgb(0xD8CBB2),
        line: rgb(0xCDBFA5),
        text: rgb(0x2B231B),
        muted: rgb(0x5F5344),
        accent: rgb(0x9C3A18),
        gold: rgb(0x70500A),
        on_accent: rgb(0xFFF8EC),
        cards: [rgb(0x1F4F52), rgb(0x5A2A40)],
        on_card: rgb(0xFFF8EC),
    },
    Theme {
        id: "ice",
        name: "Gelo",
        light: true,
        bg: rgb(0xF3F6FA),
        side: rgb(0xE6ECF3),
        surface: rgb(0xDAE3ED),
        hover: rgb(0xCCD8E5),
        line: rgb(0xBFCDDC),
        text: rgb(0x17212D),
        muted: rgb(0x4A596B),
        accent: rgb(0x1B57C2),
        gold: rgb(0x7A4F00),
        on_accent: rgb(0xFFFFFF),
        cards: [rgb(0x163E7A), rgb(0x4B2F7F)],
        on_card: rgb(0xFFFFFF),
    },
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn theme() -> &'static Theme {
    &THEMES[CURRENT.load(Relaxed)]
}

/// An unknown name gives the default.
pub fn choose(id: &str) {
    let i = THEMES.iter().position(|t| t.id == id).unwrap_or(0);
    CURRENT.store(i, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast ratio of WCAG, from 1 to 21.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |c: Color32| {
            let part = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b())
        };
        let (a, b) = (light(a) + 0.05, light(b) + 0.05);
        a.max(b) / a.min(b)
    }

    #[test]
    fn every_theme_can_be_read() {
        let mut poor = Vec::new();
        for t in &THEMES {
            let mut check = |what: &str, ink, on| {
                let ratio = contrast(ink, on);
                if ratio < 4.5 {
                    poor.push(format!("{}: {what} {ratio:.2}", t.name));
                }
            };
            for (place, on) in [("bg", t.bg), ("side", t.side), ("surface", t.surface)] {
                check(&format!("text on {place}"), t.text, on);
                check(&format!("muted on {place}"), t.muted, on);
                check(&format!("accent on {place}"), t.accent, on);
                check(&format!("gold on {place}"), t.gold, on);
            }
            check("text on hover", t.text, t.hover);
            check(
                "text on selection",
                t.text,
                t.bg.lerp_to_gamma(t.accent, 0.45),
            );
            if t.cards == [t.bg; 2] {
                for ink in [t.accent, t.gold, t.text] {
                    check("a black card, soft", ink.lerp_to_gamma(t.bg, 0.22), t.bg);
                }
            }
            // The recap also writes in a softer ink.
            for (fill, ink) in [
                (t.accent, t.on_accent),
                (t.gold, t.on_accent),
                (t.cards[0], t.on_card),
                (t.cards[1], t.on_card),
                (t.surface, t.text),
            ] {
                check("a card", ink, fill);
                check("a card, soft", ink.lerp_to_gamma(fill, 0.22), fill);
            }
        }
        assert!(poor.is_empty(), "hard to read:\n{}", poor.join("\n"));
    }

    #[test]
    fn themes_have_different_names() {
        for (i, a) in THEMES.iter().enumerate() {
            for b in &THEMES[i + 1..] {
                assert!(a.id != b.id && a.name != b.name);
            }
        }
    }
}
