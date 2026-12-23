//! Turns what happened into lines for the screen.
use crossterm::style::{Color, ContentStyle, StyledContent, Stylize};
use nova_core::{ChangeKind, Detail, Item, Status};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub type Line = Vec<StyledContent<String>>;

pub const BLUE: Color = Color::Blue;

pub fn plain(text: impl Into<String>) -> StyledContent<String> {
    StyledContent::new(ContentStyle::new(), text.into())
}

pub fn dim(text: impl Into<String>) -> StyledContent<String> {
    text.into().dim()
}

/// Takes out what could control the terminal. Models, files and commands can all contain such codes.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push(c),
            '\t' => out += "    ",
            '\r' => {}
            // A color code, which commands print often: drop the whole of it.
            '\x1b' if chars.next_if_eq(&'[').is_some() => while chars.next().is_some_and(|c| !('\x40'..='\x7e').contains(&c)) {},
            // Marks that hide text or turn it around would show something else than what's there.
            c if c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}') => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

pub fn letter(kind: ChangeKind) -> char {
    match kind {
        ChangeKind::Add => 'A',
        ChangeKind::Delete => 'D',
        ChangeKind::Update => 'M',
    }
}

pub fn width(line: &Line) -> usize {
    line.iter().map(|span| span.content().width()).sum()
}

/// Breaks a line between words, so that it fits. The next lines start `indent` spaces in.
pub fn wrap(line: Line, most: usize, indent: usize) -> Vec<Line> {
    if width(&line) <= most {
        return vec![line];
    }
    let most = most.max(indent + 8);
    let mut lines = vec![Line::new()];
    let mut used = 0;
    for span in line {
        let style = *span.style();
        for word in span.content().split_inclusive(' ') {
            if used + word.trim_end().width() > most && used > indent {
                lines.push(vec![plain(" ".repeat(indent))]);
                used = indent;
            }
            let mut piece = String::new();
            for c in word.chars() {
                let wide = c.width().unwrap_or(0);
                if used + wide > most {
                    if c == ' ' {
                        continue;
                    }
                    lines.last_mut().expect("never empty").push(StyledContent::new(style, std::mem::take(&mut piece)));
                    lines.push(vec![plain(" ".repeat(indent))]);
                    used = indent;
                }
                piece.push(c);
                used += wide;
            }
            lines.last_mut().expect("never empty").push(StyledContent::new(style, piece));
        }
    }
    lines
}

/// Shows Markdown a line at a time, so that an answer can appear while it's written.
#[derive(Default)]
pub struct Markdown {
    in_code: bool,
}

impl Markdown {
    pub fn line(&mut self, text: &str, most: usize) -> Vec<Line> {
        let text = clean(text);
        let start = text.trim_start();
        if start.starts_with("```") {
            self.in_code = !self.in_code;
            return vec![];
        }
        if self.in_code {
            return vec![vec![plain("  "), text.with(Color::Cyan)]]; // Not wrapped, so it can be copied as it is.
        }
        let hashes = start.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && start[hashes..].starts_with(' ') {
            return wrap(vec![start[hashes..].trim().replace("**", "").bold()], most, 0);
        }
        let mut indent = text.len() - start.len();
        let digits = start.chars().take_while(char::is_ascii_digit).count();
        if ["- ", "* ", "• "].iter().any(|mark| start.starts_with(mark)) {
            indent += 2;
        } else if digits > 0 && start[digits..].starts_with(". ") {
            indent += digits + 2;
        }
        wrap(inline(&text), most, indent.min(most / 2))
    }
}

/// `**bold**` and `` `code` ``.
fn inline(text: &str) -> Line {
    let mut line = Line::new();
    for (i, part) in text.split('`').enumerate() {
        // An odd part is code, unless its closing mark is missing.
        if i % 2 == 1 && i < text.matches('`').count() {
            line.push(part.to_string().with(Color::Cyan));
            continue;
        }
        if i % 2 == 1 {
            line.push(plain("`"));
        }
        let marks = part.matches("**").count();
        for (j, piece) in part.split("**").enumerate() {
            if j % 2 == 1 && j < marks {
                line.push(piece.to_string().bold());
            } else {
                line.push(plain(if j % 2 == 1 { format!("**{piece}") } else { piece.into() }));
            }
        }
    }
    line.retain(|span| !span.content().is_empty());
    line
}

/// What the person asked, so it stands out when scrolling back.
pub fn asked(text: &str, most: usize) -> Vec<Line> {
    let mut lines = vec![Line::new()];
    for (i, text) in clean(text).lines().enumerate() {
        let mark = if i == 0 { "› ".to_string().with(BLUE).bold() } else { plain("  ") };
        lines.extend(wrap(vec![mark, text.to_string().bold()], most, 2));
    }
    lines
}

/// A command or a file change that ended. Answers are shown while they're written.
pub fn item(item: &Item, most: usize) -> Vec<Line> {
    let mut lines = vec![Line::new()];
    match &item.detail {
        Detail::CommandExecution { command, aggregated_output, exit_code, status } => {
            let (mark, verb) = match status {
                Status::Completed => ("• ".to_string().green(), "Ran "),
                Status::Declined => ("• ".to_string().yellow(), "Not allowed "),
                _ => ("• ".to_string().red(), "Ran "),
            };
            lines.extend(code(vec![mark, verb.to_string().bold()], command, most, 6));
            let output = clean(aggregated_output);
            let output: Vec<&str> = output.trim_end().lines().collect();
            let shown = &output[output.len().saturating_sub(5)..];
            if output.len() > shown.len() {
                lines.push(vec![dim(format!("  … {} more lines", output.len() - shown.len()))]);
            }
            lines.extend(shown.iter().map(|text| cut(vec![dim(format!("  {text}"))], most)));
            if *status == Status::Failed {
                lines.push(vec![exit_code.map_or("  stopped".into(), |code| format!("  exit code {code}")).red()]);
            }
        }
        Detail::FileChange { changes, status, patch, error } => {
            let (mark, verb) = match status {
                Status::Completed => ("• ".to_string().green(), "Changed "),
                Status::Declined => ("• ".to_string().yellow(), "Not allowed to change "),
                _ => ("• ".to_string().red(), "Couldn't change "),
            };
            let mut files: Vec<String> = changes.iter().map(|c| clean(&c.path)).collect();
            files.dedup();
            lines.extend(wrap(vec![mark, verb.to_string().bold(), plain(files.join(", "))], most, 2));
            if let Some(error) = error {
                lines.extend(clean(error).lines().take(6).map(|text| cut(vec![format!("  {text}").red()], most)));
            } else if *status == Status::Completed {
                lines.extend(patch_lines(patch, most, files.len() > 1));
            }
        }
        Detail::WebSearch { query } => lines.push(cut(vec!["• ".to_string().green(), "Searched the web ".to_string().bold(), plain(clean(query))], most)),
        Detail::AgentMessage { .. } | Detail::Reasoning { .. } => lines.clear(),
    }
    lines
}

/// A command after its label, at most `rows` lines of it.
pub fn code(label: Line, command: &str, most: usize, rows: usize) -> Vec<Line> {
    let command = clean(command);
    let mut lines: Vec<Line> = Vec::new();
    let mut first = Some(label);
    for text in command.lines() {
        let mut line = first.take().unwrap_or_else(|| vec![plain("    ")]);
        line.push(text.to_string().with(Color::Cyan));
        lines.extend(wrap(line, most, 4));
    }
    if lines.len() > rows {
        let more = lines.len() - rows;
        lines.truncate(rows);
        lines.push(vec![dim(format!("    … {more} more lines"))]);
    }
    lines
}

fn patch_lines(patch: &str, most: usize, name_files: bool) -> Vec<Line> {
    let mut lines = Vec::new();
    for text in clean(patch).lines() {
        let line = match text.chars().next() {
            Some('+') => format!("  {text}").green(),
            Some('-') => format!("  {text}").red(),
            Some('*') if name_files && text.contains(" File: ") => format!("  {}", text.trim_start_matches("*** ")).bold(),
            Some('*') => continue,
            Some('@') => dim(format!("  {text}")),
            _ => dim(format!("  {text}")),
        };
        lines.push(cut(vec![line], most));
    }
    const MOST: usize = 40;
    if lines.len() > MOST {
        let more = lines.len() - MOST;
        lines.truncate(MOST);
        lines.push(vec![dim(format!("  … {more} more lines. /diff shows everything"))]);
    }
    lines
}

/// The output of `git diff`.
pub fn diff(text: &str) -> Vec<Line> {
    clean(text)
        .lines()
        .map(|text| {
            let text = text.to_string();
            vec![match text.chars().next() {
                _ if text.starts_with("diff ") => text.bold(),
                _ if text.starts_with("+++") || text.starts_with("---") || text.starts_with("index ") => text.dim(),
                Some('+') => text.green(),
                Some('-') => text.red(),
                Some('@') => text.with(Color::Cyan),
                _ => plain(text),
            }]
        })
        .collect()
}

/// Cuts a line that's too long, instead of wrapping it.
pub fn cut(line: Line, most: usize) -> Line {
    if width(&line) <= most {
        return line;
    }
    let mut left = most.saturating_sub(1);
    let mut out = Line::new();
    for span in line {
        let text: String = span.content().chars().take_while(|c| c.width().unwrap_or(0) <= left && { left -= c.width().unwrap_or(0); true }).collect();
        let whole = text.len() == span.content().len();
        out.push(StyledContent::new(*span.style(), text));
        if !whole {
            break;
        }
    }
    out.push(dim("…"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|line| line.iter().map(|span| span.content().as_str()).collect()).collect()
    }

    #[test]
    fn takes_out_terminal_codes() {
        assert_eq!(clean("a\x1b[31mred\x1b[0m\tb\r\n"), "ared    b\n");
        assert_eq!(clean("x\x1b]0;title\x07"), "x\u{FFFD}]0;title\u{FFFD}");
        assert_eq!(clean("rm\u{202E}x"), "rm\u{FFFD}x");
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(text(&wrap(vec![plain("- one two three four")], 12, 2)), ["- one two ", "  three four"]);
        assert_eq!(text(&wrap(vec![plain("abcdefghijklmnop")], 10, 0)), ["abcdefghij", "klmnop"]);
        for line in wrap(inline("some **bold words here** and `code that is long` 日本語日本語日本語日本語"), 14, 2) {
            assert!(width(&line) <= 15, "{:?}", text(&[line]));
        }
    }

    #[test]
    fn shows_markdown() {
        let mut markdown = Markdown::default();
        assert_eq!(text(&markdown.line("## A **title**", 40)), ["A title"]);
        assert_eq!(text(&markdown.line("use `a*b` and **this**, not 2 ** 3 or ` alone", 80)), ["use a*b and this, not 2 ** 3 or ` alone"]);
        assert!(markdown.line("```rust", 40).is_empty());
        assert_eq!(text(&markdown.line("# not a title", 40)), ["  # not a title"]);
    }

    #[test]
    fn cuts_long_lines() {
        assert_eq!(text(&[cut(vec![plain("abc"), plain("defgh")], 6)]), ["abcde…"]);
    }
}
