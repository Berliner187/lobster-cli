//! Палитра в духе Elba (роли a1..a5), плюс собственный пресет Lobster.

use ratatui::style::{Color, Style};

pub type Rgb = (u8, u8, u8);

/// a1 подсказки и номера, a2 заголовки, a3 вторичный текст и линии,
/// a4 основной текст, a5 акцент (логотип, маркер выбора).
#[derive(Clone, Copy)]
pub struct Palette {
    pub a1: Rgb,
    pub a2: Rgb,
    pub a3: Rgb,
    pub a4: Rgb,
    pub a5: Rgb,
    pub bg: Rgb,
    pub err: Rgb,
    pub ok: Rgb,
}

pub const PRESETS: &[(&str, Palette)] = &[
    (
        "Lobster",
        Palette {
            a1: (0xEA, 0xE7, 0xE3),
            a2: (0xBD, 0xB4, 0xAA),
            a3: (0x9C, 0x97, 0x92),
            a4: (0xFF, 0xFF, 0xFF),
            a5: (0xE8, 0x73, 0x5A),
            bg: (0x0A, 0x18, 0x23),
            err: (0xE0, 0x55, 0x6F),
            ok: (0x7F, 0xC8, 0xA0),
        },
    ),
    (
        "Delta",
        Palette {
            a1: (0xEA, 0xE7, 0xE3),
            a2: (0xBD, 0xB4, 0xAA),
            a3: (0x9C, 0x97, 0x92),
            a4: (0xFF, 0xFF, 0xFF),
            a5: (0x5F, 0xC5, 0x99),
            bg: (0x0A, 0x18, 0x23),
            err: (0xE0, 0x55, 0x6F),
            ok: (0x7F, 0xC8, 0xA0),
        },
    ),
    (
        "Mint",
        Palette {
            a1: (0x7E, 0xC8, 0xA0),
            a2: (0xB4, 0xB0, 0xE0),
            a3: (0x5E, 0x9C, 0x7E),
            a4: (0xE8, 0xF5, 0xEE),
            a5: (0x7E, 0xC8, 0xA0),
            bg: (0x0A, 0x18, 0x23),
            err: (0xE0, 0x55, 0x6F),
            ok: (0x7E, 0xC8, 0xA0),
        },
    ),
    (
        "Amber",
        Palette {
            a1: (0xF0, 0xDF, 0xC0),
            a2: (0xC9, 0xA8, 0x6A),
            a3: (0x9A, 0x86, 0x5E),
            a4: (0xFF, 0xF6, 0xE5),
            a5: (0xE8, 0xA3, 0x3D),
            bg: (0x14, 0x10, 0x0A),
            err: (0xE0, 0x55, 0x6F),
            ok: (0xA8, 0xC8, 0x7F),
        },
    ),
    (
        "Ice",
        Palette {
            a1: (0xD6, 0xE8, 0xF5),
            a2: (0xA9, 0xB8, 0xE8),
            a3: (0x7A, 0x93, 0xA8),
            a4: (0xFF, 0xFF, 0xFF),
            a5: (0x7F, 0xB8, 0xE8),
            bg: (0x08, 0x12, 0x1C),
            err: (0xE0, 0x55, 0x6F),
            ok: (0x7F, 0xE8, 0xC0),
        },
    ),
    (
        "Mono",
        Palette {
            a1: (0xE0, 0xE0, 0xE0),
            a2: (0xB8, 0xB8, 0xB8),
            a3: (0x80, 0x80, 0x80),
            a4: (0xFF, 0xFF, 0xFF),
            a5: (0xD0, 0xD0, 0xD0),
            bg: (0x10, 0x10, 0x10),
            err: (0xE0, 0x55, 0x6F),
            ok: (0xC0, 0xE0, 0xC0),
        },
    ),
];

pub fn preset(name: &str) -> Palette {
    PRESETS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, p)| *p)
        .unwrap_or(PRESETS[0].1)
}

#[derive(Clone, Copy)]
pub struct ThemeCtx {
    pub pal: Palette,
    pub truecolor: bool,
    pub paint_bg: bool,
}

fn q6(x: u8) -> u8 {
    ((x as u16 * 5 + 127) / 255) as u8
}

impl ThemeCtx {
    pub fn new(pal: Palette, paint_bg: bool) -> Self {
        let ct = std::env::var("COLORTERM").unwrap_or_default().to_lowercase();
        ThemeCtx { pal, truecolor: ct.contains("truecolor") || ct.contains("24bit"), paint_bg }
    }

    pub fn c(&self, (r, g, b): Rgb) -> Color {
        if self.truecolor {
            Color::Rgb(r, g, b)
        } else {
            Color::Indexed(16 + 36 * q6(r) + 6 * q6(g) + q6(b))
        }
    }

    pub fn s(&self, rgb: Rgb) -> Style {
        Style::default().fg(self.c(rgb))
    }
    pub fn a1(&self) -> Style {
        self.s(self.pal.a1)
    }
    pub fn a2(&self) -> Style {
        self.s(self.pal.a2)
    }
    pub fn a3(&self) -> Style {
        self.s(self.pal.a3)
    }
    pub fn a4(&self) -> Style {
        self.s(self.pal.a4)
    }
    pub fn a5(&self) -> Style {
        self.s(self.pal.a5)
    }
    pub fn err(&self) -> Style {
        self.s(self.pal.err)
    }
    pub fn ok(&self) -> Style {
        self.s(self.pal.ok)
    }
}

pub fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_preset_falls_back_to_first() {
        assert_eq!(preset("nope").a5, PRESETS[0].1.a5);
        assert_eq!(preset("delta").a5, (0x5F, 0xC5, 0x99));
    }

    #[test]
    fn blend_endpoints() {
        assert_eq!(blend((0, 0, 0), (200, 100, 50), 0.0), (0, 0, 0));
        assert_eq!(blend((0, 0, 0), (200, 100, 50), 1.0), (200, 100, 50));
    }
}
