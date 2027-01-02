// NexDesk, ZNDX Software
//! Writes what a terminal shows to a file, as plain text without colours and cursor movements.
use alacritty_terminal::vte::{Params, Parser, Perform};
use std::fs::File;
use std::io::Write;

/// A line longer than this is split, so that endless text takes no memory.
const LONGEST: usize = 10_000;

pub(crate) struct Log {
    file: File,
    parser: Parser,
    text: Text,
}

/// The line that is being written, and the lines that are done.
#[derive(Default)]
struct Text {
    line: Vec<char>,
    column: usize,
    done: String,
    /// A full-screen program, such as an editor, has the screen. It leaves nothing readable.
    other_screen: bool,
}

impl Log {
    pub fn new(file: File) -> Self {
        Self {
            file,
            parser: Parser::new(),
            text: Text::default(),
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.text, bytes);
        if !self.text.done.is_empty() {
            // shortcut: a full disk ends the log without a word, tell the user when that happens.
            let _ = self.file.write_all(self.text.done.as_bytes());
            self.text.done.clear();
        }
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if !self.text.line.is_empty() {
            self.text.end_line();
            let _ = self.file.write_all(self.text.done.as_bytes());
        }
    }
}

impl Text {
    fn end_line(&mut self) {
        let line: String = self.line.drain(..).collect();
        self.done.push_str(line.trim_end());
        self.done.push_str("\r\n");
        self.column = 0;
    }
}

impl Perform for Text {
    fn print(&mut self, c: char) {
        if self.other_screen {
            return;
        }
        if self.column >= LONGEST {
            self.end_line();
        }
        if self.line.len() <= self.column {
            self.line.resize(self.column + 1, ' ');
        }
        self.line[self.column] = c;
        self.column += 1;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            _ if self.other_screen => {}
            b'\n' => self.end_line(),
            b'\r' => self.column = 0,
            b'\t' => self.column = (self.column / 8 + 1) * 8,
            0x08 => self.column = self.column.saturating_sub(1),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, marks: &[u8], _: bool, action: char) {
        let number = |i: usize| {
            let value = params.iter().nth(i).and_then(|p| p.first());
            usize::from(value.copied().unwrap_or(0))
        };
        match (action, marks) {
            ('h' | 'l', b"?") if params.iter().any(|p| matches!(p, [47 | 1047 | 1049])) => {
                self.other_screen = action == 'h';
            }
            _ if self.other_screen || !marks.is_empty() => {}
            ('C', _) => self.column += number(0).max(1),
            ('D', _) => self.column = self.column.saturating_sub(number(0).max(1)),
            ('G', _) => self.column = number(0).max(1) - 1,
            // The start of another line, as when the screen is cleared.
            ('H', _) if number(1) < 2 && !self.line.is_empty() => self.end_line(),
            ('H', _) => self.column = number(1).max(1) - 1,
            ('K', _) if number(0) == 0 => self.line.truncate(self.column),
            _ => {}
        }
        self.column = self.column.min(LONGEST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logged(text: &str) -> String {
        let mut out = Text::default();
        Parser::new().advance(&mut out, text.as_bytes());
        if !out.line.is_empty() {
            out.end_line();
        }
        out.done
    }

    #[test]
    fn keeps_the_text_and_drops_the_rest() {
        assert_eq!(
            logged("\x1b[1;32mola@srv\x1b[0m:~$ ls\r\na  b\r\n"),
            "ola@srv:~$ ls\r\na  b\r\n"
        );
        // Corrected while typing, a progress bar, and a title.
        assert_eq!(logged("lsx\x08 \x08 -l\r\n"), "ls -l\r\n");
        assert_eq!(logged("10%\r100%\r\n\x1b]0;title\x07æ"), "100%\r\næ\r\n");
        assert_eq!(logged("a\x1b[?1049hvim\r\n\x1b[?1049lb\r\n"), "ab\r\n");
        assert_eq!(logged("$ clear\x1b[H\x1b[2J$ "), "$ clear\r\n$\r\n");
        assert_eq!(logged("abc\x1b[2D\x1b[K\x1b[3Cd"), "a   d\r\n");
    }

    #[test]
    fn an_endless_line_takes_no_memory() {
        let text = "x".repeat(3 * LONGEST) + &"\x1b[65535C\t".repeat(50) + "y";
        assert!(logged(&text).lines().all(|l| l.len() <= LONGEST));
    }
}
