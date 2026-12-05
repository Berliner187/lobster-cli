//! Простая форма: поля ввода и поля-выбор (Left/Right/Space листают варианты).

use crate::theme::ThemeCtx;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};

const MAX_LEN: usize = 128;

pub struct Field {
    pub label: &'static str,
    pub value: String,
    pub choices: Option<&'static [&'static str]>,
}

impl Field {
    pub fn new(label: &'static str) -> Field {
        Field { label, value: String::new(), choices: None }
    }

    pub fn with(label: &'static str, value: &str) -> Field {
        Field { label, value: value.to_string(), choices: None }
    }

    pub fn choice(label: &'static str, choices: &'static [&'static str]) -> Field {
        Field { label, value: choices[0].to_string(), choices: Some(choices) }
    }

    fn cycle(&mut self, step: isize) {
        if let Some(ch) = self.choices {
            let cur = ch.iter().position(|c| *c == self.value).unwrap_or(0) as isize;
            let next = (cur + step).rem_euclid(ch.len() as isize) as usize;
            self.value = ch[next].to_string();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FormEvent {
    None,
    Submit,
    Cancel,
}

pub struct Form {
    pub fields: Vec<Field>,
    pub focus: usize,
}

impl Form {
    pub fn new(fields: Vec<Field>) -> Form {
        Form { fields, focus: 0 }
    }

    pub fn value(&self, i: usize) -> &str {
        &self.fields[i].value
    }

    pub fn key(&mut self, k: KeyEvent) -> FormEvent {
        let n = self.fields.len();
        match k.code {
            KeyCode::Esc => return FormEvent::Cancel,
            KeyCode::Enter => {
                if self.focus + 1 >= n {
                    return FormEvent::Submit;
                }
                self.focus += 1;
            }
            KeyCode::Tab | KeyCode::Down => self.focus = (self.focus + 1) % n,
            KeyCode::BackTab | KeyCode::Up => self.focus = (self.focus + n - 1) % n,
            KeyCode::Left => self.fields[self.focus].cycle(-1),
            KeyCode::Right => self.fields[self.focus].cycle(1),
            KeyCode::Backspace => {
                let f = &mut self.fields[self.focus];
                if f.choices.is_none() {
                    f.value.pop();
                }
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                let f = &mut self.fields[self.focus];
                if f.choices.is_some() {
                    if c == ' ' {
                        f.cycle(1);
                    }
                } else if !c.is_control() && f.value.chars().count() < MAX_LEN {
                    f.value.push(c);
                }
            }
            _ => {}
        }
        FormEvent::None
    }

    pub fn paste(&mut self, text: &str) {
        let f = &mut self.fields[self.focus];
        if f.choices.is_some() {
            return;
        }
        for c in text.chars().filter(|c| !c.is_control()) {
            if f.value.chars().count() < MAX_LEN {
                f.value.push(c);
            }
        }
    }

    pub fn lines(&self, th: &ThemeCtx, blink: bool) -> Vec<Line<'static>> {
        let label_w = self.fields.iter().map(|f| f.label.chars().count()).max().unwrap_or(0) + 2;
        self.fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let focused = i == self.focus;
                let mut spans = vec![
                    Span::raw(" "),
                    Span::styled(if focused { ">" } else { " " }, th.a5()),
                    Span::styled(format!("{:<label_w$}", f.label), th.a1()),
                ];
                if f.choices.is_some() {
                    spans.push(Span::styled(format!("< {} >", f.value), if focused { th.a4() } else { th.a2() }));
                } else {
                    spans.push(Span::styled(f.value.clone(), th.a4()));
                    if focused {
                        spans.push(Span::styled(if blink { "\u{2588}" } else { " " }, th.a4()));
                    }
                }
                Line::from(spans)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn form() -> Form {
        Form::new(vec![Field::new("Name:"), Field::choice("Kind:", &["site", "bot"]), Field::new("Log:")])
    }

    #[test]
    fn typing_enter_moves_and_submits() {
        let mut f = form();
        assert_eq!(f.key(key(KeyCode::Char('a'))), FormEvent::None);
        assert_eq!(f.value(0), "a");
        f.key(key(KeyCode::Enter));
        assert_eq!(f.focus, 1);
        f.key(key(KeyCode::Enter));
        assert_eq!(f.key(key(KeyCode::Enter)), FormEvent::Submit);
    }

    #[test]
    fn choice_cycles_and_ignores_typing() {
        let mut f = form();
        f.focus = 1;
        f.key(key(KeyCode::Char('x')));
        assert_eq!(f.value(1), "site");
        f.key(key(KeyCode::Right));
        assert_eq!(f.value(1), "bot");
        f.key(key(KeyCode::Right));
        assert_eq!(f.value(1), "site");
        f.key(key(KeyCode::Left));
        assert_eq!(f.value(1), "bot");
        f.key(key(KeyCode::Char(' ')));
        assert_eq!(f.value(1), "site");
    }

    #[test]
    fn backspace_tab_and_esc() {
        let mut f = form();
        f.key(key(KeyCode::Char('a')));
        f.key(key(KeyCode::Char('b')));
        f.key(key(KeyCode::Backspace));
        assert_eq!(f.value(0), "a");
        f.key(key(KeyCode::Up));
        assert_eq!(f.focus, 2);
        f.key(key(KeyCode::Tab));
        assert_eq!(f.focus, 0);
        assert_eq!(f.key(key(KeyCode::Esc)), FormEvent::Cancel);
    }

    #[test]
    fn paste_strips_control_chars() {
        let mut f = form();
        f.paste("ab\ncd\x1b");
        assert_eq!(f.value(0), "abcd");
    }
}
