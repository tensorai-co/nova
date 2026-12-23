//! Draws in the normal terminal, not on a screen of its own, so scrolling, searching and copying keep working.
//! What's finished is printed once and scrolls away. Below it is a small part that's drawn again and again.
use std::io::{self, Stdout, Write, stdout};

use crossterm::{
    cursor::{MoveToColumn, MoveUp}, event::{DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags},
    execute, queue, style::{Print, PrintStyledContent}, terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate},
};

use crate::render::{Line, cut, width};

pub struct Screen {
    out: Stdout,
    /// How wide each line of the live part is, and where the cursor is in it.
    live: Vec<usize>,
    cursor: (usize, usize),
    keyboard: bool,
}

impl Screen {
    pub fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        // Lets terminals that can tell Shift+Enter from Enter.
        let keyboard = terminal::supports_keyboard_enhancement().unwrap_or(false);
        let mut out = stdout();
        execute!(out, EnableBracketedPaste)?;
        if keyboard {
            execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
        }
        // A crash would otherwise leave the terminal unusable.
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = terminal::disable_raw_mode();
            before(info);
        }));
        Ok(Self { out, live: vec![], cursor: (0, 0), keyboard })
    }

    pub fn size() -> (usize, usize) {
        let (columns, rows) = terminal::size().unwrap_or((80, 24));
        (usize::from(columns).max(20), usize::from(rows).max(8))
    }

    /// Prints `done` for good, and draws `live` below it with the cursor at (row, column).
    pub fn draw(&mut self, done: &mut Vec<Line>, live: Vec<Line>, cursor: (usize, usize)) -> io::Result<()> {
        let (columns, rows) = Self::size();
        queue!(self.out, BeginSynchronizedUpdate, MoveToColumn(0))?;
        // After the window got narrower, the terminal wrapped the lines that no longer fit.
        let up: usize = self.live.iter().take(self.cursor.0).map(|w| w.div_ceil(columns).max(1)).sum::<usize>() + self.cursor.1 / columns;
        if up > 0 {
            queue!(self.out, MoveUp(up as u16))?;
        }
        queue!(self.out, Clear(ClearType::FromCursorDown))?;
        for line in done.drain(..) {
            self.print(line)?;
            queue!(self.out, Print("\r\n"))?;
        }
        // The last lines matter most when there's no room for all.
        let skip = live.len().saturating_sub(rows - 1);
        let live: Vec<Line> = live.into_iter().skip(skip).map(|line| cut(line, columns - 1)).collect();
        self.live = live.iter().map(width).collect();
        self.cursor = (cursor.0.saturating_sub(skip), cursor.1.min(columns - 1));
        let last = live.len().saturating_sub(1);
        for (i, line) in live.into_iter().enumerate() {
            self.print(line)?;
            if i < last {
                queue!(self.out, Print("\r\n"))?;
            }
        }
        let up = last.saturating_sub(self.cursor.0);
        if up > 0 {
            queue!(self.out, MoveUp(up as u16))?;
        }
        queue!(self.out, MoveToColumn(self.cursor.1 as u16), EndSynchronizedUpdate)?;
        self.out.flush()
    }

    fn print(&mut self, line: Line) -> io::Result<()> {
        line.into_iter().try_for_each(|span| queue!(self.out, PrintStyledContent(span)))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.draw(&mut vec![], vec![], (0, 0));
        if self.keyboard {
            let _ = execute!(self.out, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(self.out, DisableBracketedPaste);
        let _ = terminal::disable_raw_mode();
    }
}
