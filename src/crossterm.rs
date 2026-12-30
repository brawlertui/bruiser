use std::io::{self, Write};
use std::time::Duration;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event as CrosstermEvent, KeyCode as CrosstermKey, KeyEventKind};
use crossterm::style::{
    Attribute, Color as CrosstermColor, ResetColor, SetAttribute, SetBackgroundColor,
    SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};

use crate::backend::Backend;
use crate::buffer::Buffer;
use crate::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crate::style::Color;

/// Crossterm backend that draws to standard output.
pub struct CrosstermBackend<W: Write> {
    writer: W,
    restore_on_panic: bool,
}

impl CrosstermBackend<io::Stdout> {
    /// Open the process terminal. A panic restores this session.
    pub fn stdout() -> Self {
        Self {
            writer: io::stdout(),
            restore_on_panic: true,
        }
    }
}

impl<W: Write> CrosstermBackend<W> {
    /// Draw to `writer`. This does not take over panic restoration.
    ///
    /// Use [`CrosstermBackend::stdout`] for the process terminal.
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            restore_on_panic: false,
        }
    }
}

impl<W: Write> Backend for CrosstermBackend<W> {
    fn size(&mut self) -> io::Result<(u16, u16)> {
        terminal::size()
    }

    fn draw(&mut self, buffer: &Buffer) -> io::Result<()> {
        queue!(self.writer, Clear(ClearType::All))?;
        for y in 0..buffer.height() {
            for x in 0..buffer.width() {
                let Some(cell) = buffer.get(x, y) else {
                    continue;
                };
                if cell.is_continuation() {
                    continue;
                }
                // The screen was just cleared, so untouched blank cells can stay as they are.
                if cell.symbol() == " " && cell.style() == crate::style::Style::default() {
                    continue;
                }
                queue!(self.writer, crossterm::cursor::MoveTo(x, y))?;
                write_style(&mut self.writer, cell.style())?;
                let symbol = if cell.symbol().is_empty() {
                    " "
                } else {
                    cell.symbol()
                };
                queue!(self.writer, crossterm::style::Print(symbol))?;
            }
        }
        queue!(self.writer, ResetColor, SetAttribute(Attribute::Reset))?;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    fn enter(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        if let Err(error) = execute!(self.writer, EnterAlternateScreen, Hide) {
            let _ = execute!(self.writer, Show, LeaveAlternateScreen, ResetColor);
            let _ = terminal::disable_raw_mode();
            return Err(error);
        }
        Ok(())
    }

    fn leave(&mut self) -> io::Result<()> {
        let restore = execute!(self.writer, Show, LeaveAlternateScreen, ResetColor);
        let raw = terminal::disable_raw_mode();
        restore.and(raw)
    }

    fn restores_on_panic(&self) -> bool {
        self.restore_on_panic
    }

    fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
        event::poll(timeout)
    }

    fn read_event(&mut self) -> io::Result<Event> {
        loop {
            match event::read()? {
                CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                    if let Some(code) = map_key(key.code) {
                        return Ok(Event::Key(KeyEvent {
                            code,
                            modifiers: KeyModifiers {
                                shift: key.modifiers.contains(event::KeyModifiers::SHIFT),
                                ctrl: key.modifiers.contains(event::KeyModifiers::CONTROL),
                                alt: key.modifiers.contains(event::KeyModifiers::ALT),
                            },
                        }));
                    }
                }
                CrosstermEvent::Resize(width, height) => {
                    return Ok(Event::Resize { width, height });
                }
                _ => {}
            }
        }
    }
}

fn write_style<W: Write>(writer: &mut W, style: crate::style::Style) -> io::Result<()> {
    queue!(
        writer,
        SetAttribute(Attribute::Reset),
        SetForegroundColor(map_color(style.fg)),
        SetBackgroundColor(map_color(style.bg))
    )?;
    if style.bold {
        queue!(writer, SetAttribute(Attribute::Bold))?;
    }
    if style.italic {
        queue!(writer, SetAttribute(Attribute::Italic))?;
    }
    if style.underline {
        queue!(writer, SetAttribute(Attribute::Underlined))?;
    }
    Ok(())
}

fn map_color(color: Color) -> CrosstermColor {
    match color {
        Color::Reset => CrosstermColor::Reset,
        Color::Black => CrosstermColor::Black,
        Color::Red => CrosstermColor::DarkRed,
        Color::Green => CrosstermColor::DarkGreen,
        Color::Yellow => CrosstermColor::DarkYellow,
        Color::Blue => CrosstermColor::DarkBlue,
        Color::Magenta => CrosstermColor::DarkMagenta,
        Color::Cyan => CrosstermColor::DarkCyan,
        Color::White => CrosstermColor::Grey,
        Color::BrightBlack => CrosstermColor::DarkGrey,
        Color::BrightRed => CrosstermColor::Red,
        Color::BrightGreen => CrosstermColor::Green,
        Color::BrightYellow => CrosstermColor::Yellow,
        Color::BrightBlue => CrosstermColor::Blue,
        Color::BrightMagenta => CrosstermColor::Magenta,
        Color::BrightCyan => CrosstermColor::Cyan,
        Color::BrightWhite => CrosstermColor::White,
        Color::Indexed(value) => CrosstermColor::AnsiValue(value),
        Color::Rgb(r, g, b) => CrosstermColor::Rgb { r, g, b },
    }
}

fn map_key(code: CrosstermKey) -> Option<KeyCode> {
    Some(match code {
        CrosstermKey::Char(c) => KeyCode::Char(c),
        CrosstermKey::Enter => KeyCode::Enter,
        CrosstermKey::Esc => KeyCode::Esc,
        CrosstermKey::Backspace => KeyCode::Backspace,
        CrosstermKey::Tab => KeyCode::Tab,
        CrosstermKey::BackTab => KeyCode::BackTab,
        CrosstermKey::Left => KeyCode::Left,
        CrosstermKey::Right => KeyCode::Right,
        CrosstermKey::Up => KeyCode::Up,
        CrosstermKey::Down => KeyCode::Down,
        CrosstermKey::Home => KeyCode::Home,
        CrosstermKey::End => KeyCode::End,
        CrosstermKey::PageUp => KeyCode::PageUp,
        CrosstermKey::PageDown => KeyCode::PageDown,
        CrosstermKey::Delete => KeyCode::Delete,
        CrosstermKey::Insert => KeyCode::Insert,
        CrosstermKey::F(n) => KeyCode::F(n),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;

    #[test]
    fn ordinary_red_maps_to_dark_red() {
        assert_eq!(map_color(Color::Red), CrosstermColor::DarkRed);
        assert_eq!(map_color(Color::BrightRed), CrosstermColor::Red);
        assert_eq!(map_color(Color::White), CrosstermColor::Grey);
        assert_eq!(map_color(Color::BrightWhite), CrosstermColor::White);
    }

    #[test]
    fn only_stdout_restores_on_panic() {
        assert!(CrosstermBackend::stdout().restores_on_panic());
        assert!(!CrosstermBackend::new(Vec::new()).restores_on_panic());
    }

    #[test]
    fn draw_writes_cells_and_resets_style() {
        let mut backend = CrosstermBackend::new(Vec::new());
        let mut buffer = Buffer::empty(2, 1);
        buffer.set_string(0, 0, "A", Style::new().bold());
        backend.draw(&buffer).unwrap();
        let output = String::from_utf8(backend.writer).unwrap();
        assert!(output.contains('A'));
        assert!(output.contains("\u{1b}[1m"));
    }
}
