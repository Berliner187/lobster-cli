//! Логотип: лобстер из символов. Рисуется левая половина, правая получается зеркалом.
//! Появление как у Elba: «лазер» проходит по клеткам рисунка, свежие клетки остывают
//! от белого к акцентному цвету.

use crate::theme::{ThemeCtx, blend};
use ratatui::text::{Line, Span};

pub const SWEEP_SECS: f32 = 1.4;

const WL: usize = 17; // ширина левой половины
#[cfg(test)]
const WC: usize = 7; // ширина центра (нужна только проверке в тестах)

/// (внешняя часть слева, внутренняя часть слева, центр)
const HALF: [(&str, &str, &str); 13] = [
    ("", "", "\\     /"),
    ("  .--.", "", " \\   / "),
    (" / .-'\\", "", "  \\ /  "),
    (" | |   \\____", "", "  (_)  "),
    (" \\ '-.  ___/", "", " (o o) "),
    ("  `--'\\ \\", "", "  \\v/  "),
    ("", "\\ \\_", " _/|\\_ "),
    ("", "\\_\\ /", "  /|\\  "),
    ("", "  /", " /[|]\\ "),
    ("", " _/ /", " /[|]\\ "),
    ("", "", "  [|]  "),
    ("", "", " <_|_> "),
    ("", "", " /_|_\\ "),
];

fn mirror(c: char) -> char {
    match c {
        '/' => '\\',
        '\\' => '/',
        '(' => ')',
        ')' => '(',
        '<' => '>',
        '>' => '<',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        other => other,
    }
}

/// Готовый рисунок: все строки одной ширины.
pub fn art() -> Vec<String> {
    HALF.iter()
        .map(|(outer, inner, center)| {
            let left = format!("{outer:<w$}{inner}", w = WL - inner.chars().count());
            let right: String = left.chars().rev().map(mirror).collect();
            format!("{left}{center}{right}")
        })
        .collect()
}

#[cfg(test)]
pub fn width() -> usize {
    WL * 2 + WC
}

pub fn height() -> usize {
    HALF.len()
}

/// Кадр логотипа в момент `t` секунд от начала анимации.
pub fn lines(t: f32, th: &ThemeCtx) -> Vec<Line<'static>> {
    let art = art();
    let total: usize = art.iter().map(|l| l.chars().filter(|c| *c != ' ').count()).sum();
    // 0.2 с бледные точки-намётки, затем лазер; +40 клеток, чтобы последние остыли
    let p = ((t - 0.2).max(0.0) / (SWEEP_SECS - 0.2) * (total as f32 + 40.0)).max(0.0);
    let mut n = 0usize;
    let mut out = Vec::new();
    for row in &art {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for ch in row.chars() {
            if ch == ' ' {
                spans.push(Span::raw(" "));
                continue;
            }
            let age = p - n as f32;
            n += 1;
            let span = if age < 0.0 {
                if t > 0.1 {
                    Span::styled("\u{b7}", th.s(blend(th.pal.a3, th.pal.bg, 0.55)))
                } else {
                    Span::raw(" ")
                }
            } else if age < 1.5 {
                Span::styled("\u{2588}", th.s(th.pal.a4))
            } else if age < 6.0 {
                Span::styled(ch.to_string(), th.s(th.pal.a4))
            } else if age < 40.0 {
                Span::styled(ch.to_string(), th.s(blend(th.pal.a4, th.pal.a5, (age - 6.0) / 34.0)))
            } else {
                Span::styled(ch.to_string(), th.s(th.pal.a5))
            };
            spans.push(span);
        }
        out.push(Line::from(spans));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeCtx, preset};

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn art_rows_have_equal_width() {
        let a = art();
        assert_eq!(a.len(), height());
        assert!(a.iter().all(|r| r.chars().count() == width()), "{a:#?}");
    }

    #[test]
    fn art_is_mirror_symmetric() {
        for row in art() {
            let rev: String = row.chars().rev().map(mirror).collect();
            assert_eq!(row, rev);
        }
    }

    #[test]
    fn final_frame_is_exact_art() {
        let th = ThemeCtx::new(preset("Lobster"), true);
        assert_eq!(text(&lines(SWEEP_SECS + 1.0, &th)), art());
    }

    #[test]
    fn first_frame_hides_the_art() {
        // на старте виден только «лазер» (блок) в первой клетке, самого рисунка ещё нет
        let th = ThemeCtx::new(preset("Lobster"), true);
        let got = text(&lines(0.0, &th)).join("");
        assert!(got.chars().all(|c| c == ' ' || c == '\u{2588}'), "{got}");
        assert!(got.chars().filter(|c| *c == '\u{2588}').count() <= 1);
    }
}
