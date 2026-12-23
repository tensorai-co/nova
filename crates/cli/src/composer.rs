//! The box to type in.
use crossterm::{event::{KeyCode, KeyEvent, KeyModifiers}, style::Stylize};
use unicode_width::UnicodeWidthChar;

use crate::render::{BLUE, Line, clean, dim, plain};

#[derive(Default)]
pub struct Composer {
    text: Vec<char>,
    cursor: usize,
    /// Earlier messages, and which one is shown.
    history: Vec<String>,
    shown: Option<usize>,
    draft: String,
}

impl Composer {
    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.chars().collect();
        self.cursor = self.text.len();
    }

    /// Empties the box, and remembers what was in it.
    pub fn take(&mut self) -> String {
        let text = self.text().trim().to_string();
        self.remember(&text);
        self.set("");
        text
    }

    pub fn remember(&mut self, text: &str) {
        if !text.is_empty() && self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.into());
        }
        self.shown = None;
    }

    pub fn paste(&mut self, text: &str) {
        for c in clean(&text.replace("\r\n", "\n").replace('\r', "\n")).chars() {
            self.insert(c);
        }
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
    }

    pub fn key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter => self.insert('\n'),
            KeyCode::Char('j') if control => self.insert('\n'),
            KeyCode::Char('a') if control => self.cursor = self.line_start(),
            KeyCode::Char('e') if control => self.cursor = self.line_end(),
            KeyCode::Char('b') if alt => self.cursor = self.word_left(),
            KeyCode::Char('f') if alt => self.cursor = self.word_right(),
            KeyCode::Char('b') if control => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Char('f') if control => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Char('w') if control => self.delete(self.word_left()),
            KeyCode::Backspace if alt || control => self.delete(self.word_left()),
            KeyCode::Char('u') if control => self.delete(self.line_start()),
            KeyCode::Char('k') if control => _ = self.text.drain(self.cursor..self.line_end()),
            KeyCode::Backspace => self.delete(self.cursor.saturating_sub(1)),
            KeyCode::Delete if self.cursor < self.text.len() => _ = self.text.remove(self.cursor),
            KeyCode::Left if alt || control => self.cursor = self.word_left(),
            KeyCode::Right if alt || control => self.cursor = self.word_right(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up => self.up(),
            KeyCode::Down => self.down(),
            KeyCode::Char(c) if !control && !alt => self.insert(c),
            _ => {}
        }
    }

    fn delete(&mut self, from: usize) {
        self.text.drain(from..self.cursor);
        self.cursor = from;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].iter().position(|c| *c == '\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    fn word_left(&self) -> usize {
        let end = self.text[..self.cursor].iter().rposition(|c| c.is_alphanumeric()).unwrap_or(0);
        self.text[..end].iter().rposition(|c| !c.is_alphanumeric()).map_or(0, |i| i + 1)
    }

    fn word_right(&self) -> usize {
        let start = self.text[self.cursor..].iter().position(|c| c.is_alphanumeric()).map_or(self.text.len(), |i| self.cursor + i);
        self.text[start..].iter().position(|c| !c.is_alphanumeric()).map_or(self.text.len(), |i| start + i)
    }

    /// A line up, or an earlier message from the first line.
    fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = self.cursor - start;
            self.cursor = start - 1;
            self.cursor = (self.line_start() + column).min(start - 1);
        } else if let Some(earlier) = self.shown.unwrap_or(self.history.len()).checked_sub(1) {
            if self.shown.is_none() {
                self.draft = self.text();
            }
            self.shown = Some(earlier);
            self.set(&self.history[earlier].clone());
        }
    }

    fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = self.cursor - self.line_start();
            self.cursor = end + 1;
            self.cursor = (end + 1 + column).min(self.line_end());
        } else if let Some(shown) = self.shown {
            self.shown = (shown + 1 < self.history.len()).then_some(shown + 1);
            let text = self.shown.map_or_else(|| self.draft.clone(), |i| self.history[i].clone());
            self.set(&text);
        }
    }

    /// The box's lines, at most `rows` of them, and where the cursor is.
    pub fn draw(&self, columns: usize, rows: usize, hint: &str) -> (Vec<Line>, (usize, usize)) {
        if self.text.is_empty() {
            return (vec![vec!["› ".to_string().with(BLUE), dim(hint)]], (0, 2));
        }
        let most = columns.saturating_sub(3).max(8);
        let (mut lines, mut used, mut cursor) = (vec![String::new()], 0, (0, 2));
        for (i, c) in self.text.iter().copied().chain([' ']).enumerate() {
            let wide = c.width().unwrap_or(0);
            if c != '\n' && used + wide > most {
                lines.push(String::new());
                used = 0;
            }
            if i == self.cursor {
                cursor = (lines.len() - 1, used + 2);
            }
            if c == '\n' {
                lines.push(String::new());
                used = 0;
            } else {
                lines.last_mut().expect("never empty").push(c);
                used += wide;
            }
        }
        let skip = (cursor.0 + 1).saturating_sub(rows);
        let lines = lines.into_iter().enumerate().skip(skip).take(rows).map(|(i, text)| vec![if i == 0 { "› ".to_string().with(BLUE) } else { plain("  ") }, plain(text)]).collect();
        (lines, (cursor.0 - skip, cursor.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(composer: &mut Composer, code: KeyCode, modifiers: KeyModifiers) {
        composer.key(KeyEvent::new(code, modifiers));
    }

    #[test]
    fn edits_text() {
        let mut c = Composer::default();
        c.paste("hello big world\r\nline two");
        press(&mut c, KeyCode::Up, KeyModifiers::NONE);
        press(&mut c, KeyCode::Left, KeyModifiers::ALT);
        press(&mut c, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(c.text(), "big world\nline two");
        press(&mut c, KeyCode::Char('a'), KeyModifiers::CONTROL);
        press(&mut c, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(c.text(), "\nline two");
        press(&mut c, KeyCode::Down, KeyModifiers::NONE);
        press(&mut c, KeyCode::End, KeyModifiers::NONE);
        press(&mut c, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(c.text(), "\nline ");
    }

    #[test]
    fn goes_through_earlier_messages() {
        let mut c = Composer::default();
        c.set("one");
        c.take();
        c.set("two");
        c.take();
        c.set("draft");
        press(&mut c, KeyCode::Up, KeyModifiers::NONE);
        press(&mut c, KeyCode::Up, KeyModifiers::NONE);
        press(&mut c, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(c.text(), "one");
        press(&mut c, KeyCode::Down, KeyModifiers::NONE);
        press(&mut c, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(c.text(), "draft");
    }

    #[test]
    fn keeps_the_cursor_in_view() {
        let mut c = Composer::default();
        c.paste(&"word ".repeat(40));
        let (lines, cursor) = c.draw(30, 3, "");
        assert_eq!((lines.len(), cursor.0), (3, 2));
        assert!(cursor.1 < 30);
        c.set("日本");
        assert_eq!(c.draw(30, 3, "").1, (0, 6));
    }
}
