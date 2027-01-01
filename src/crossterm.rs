use std::io::{self, Write};
use std::time::Duration;
#[cfg(any(not(target_os = "linux"), test))]
use std::time::Instant;

use crossterm::cursor::{Hide, MoveTo, Show};
#[cfg(any(not(target_os = "linux"), test))]
use crossterm::event::{
    self, Event as CrosstermEvent, KeyCode as CrosstermKey, KeyEventKind,
    MouseEventKind as CrosstermMouse,
};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::style::{
    Attribute, Color as CrosstermColor, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};

use crate::backend::{Backend, Run};
use crate::event::Event;
#[cfg(any(not(target_os = "linux"), test))]
use crate::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
#[cfg(target_os = "linux")]
use crate::jab::linux::{
    LinuxReader, SHUTDOWN_DRAIN_LIMIT, closed_error, drain_stdout_input_on_panic,
    is_closure_io_error, is_stdin_hung_up, normalise_closure_error,
};
use crate::style::{Color, Style};

/// Crossterm backend that draws to standard output.
pub struct CrosstermBackend<W: Write> {
    writer: W,
    restore_on_panic: bool,
    /// Found by `poll_event`, waiting for `read_event`.
    pending: Option<Event>,
    /// Jab's independent non-blocking Linux input reader (boxed to keep
    /// `CrosstermBackend` small on the stack).
    #[cfg(target_os = "linux")]
    reader: Option<Box<LinuxReader>>,
}

impl CrosstermBackend<io::Stdout> {
    /// Open the process terminal. A panic restores this session.
    pub fn stdout() -> Self {
        Self {
            writer: io::stdout(),
            restore_on_panic: true,
            pending: None,
            #[cfg(target_os = "linux")]
            reader: None,
        }
    }

    /// Restore the terminal from the panic hook. On Linux, performs a bounded,
    /// allocation-free, lock-free drain while still in raw mode if the live
    /// stdout session panicked mid-payload.
    pub(crate) fn leave_for_panic(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        drain_stdout_input_on_panic();
        self.leave()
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
            pending: None,
            #[cfg(target_os = "linux")]
            reader: None,
        }
    }

    #[cfg(target_os = "linux")]
    fn ensure_reader(&mut self) -> io::Result<&mut LinuxReader> {
        if self.reader.is_none() {
            self.reader = Some(Box::new(LinuxReader::open(self.restore_on_panic)?));
        }
        Ok(self.reader.as_deref_mut().expect("reader was just opened"))
    }
}

impl<W: Write> Backend for CrosstermBackend<W> {
    fn size(&mut self) -> io::Result<(u16, u16)> {
        terminal::size()
    }

    fn clear(&mut self) -> io::Result<()> {
        // Reset first: some terminals clear to the current background colour.
        queue!(
            self.writer,
            SetAttribute(Attribute::Reset),
            Clear(ClearType::All)
        )
    }

    fn draw(&mut self, runs: &[Run<'_>]) -> io::Result<()> {
        let mut style = Style::default();
        for run in runs {
            let mut placed = false;
            for (x, cell) in (run.x..).zip(run.cells) {
                if cell.is_continuation() {
                    continue;
                }
                if !placed {
                    queue!(self.writer, MoveTo(x, run.y))?;
                }
                if cell.style() != style {
                    style = cell.style();
                    write_style(&mut self.writer, style)?;
                }
                let symbol = cell.symbol();
                if cell.width() == 2 && symbol.chars().nth(1).is_some() {
                    // Some terminals draw a joined emoji one column wide.
                    // Blank both columns so nothing old shows in the second.
                    queue!(self.writer, Print("  "), MoveTo(x, run.y))?;
                }
                queue!(self.writer, Print(symbol))?;
                // Terminals agree on how far ASCII moves the cursor, but not on
                // every other character, so say where the next cell goes.
                placed = symbol.is_ascii();
            }
        }
        if style != Style::default() {
            queue!(self.writer, SetAttribute(Attribute::Reset))?;
        }
        Ok(())
    }

    fn set_cursor(&mut self, position: Option<(u16, u16)>) -> io::Result<()> {
        match position {
            Some((x, y)) => queue!(self.writer, MoveTo(x, y), Show),
            None => queue!(self.writer, Hide),
        }
    }

    fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        if enabled {
            execute!(self.writer, EnableMouseCapture)
        } else {
            execute!(self.writer, DisableMouseCapture)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    fn enter(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        let resuming = self.reader.is_some();

        if let Err(error) = terminal::enable_raw_mode() {
            #[cfg(target_os = "linux")]
            if resuming && (is_closure_io_error(&error) || is_stdin_hung_up()) {
                if let Some(reader) = self.reader.as_deref_mut() {
                    reader.mark_closed();
                }
                return Err(closed_error());
            }
            return Err(error);
        }
        #[cfg(target_os = "linux")]
        {
            let reader_result = if let Some(reader) = self.reader.as_deref_mut() {
                // Re-entering after a caught panic: replace the descriptor
                // while keeping the parser's discarding state and resize
                // notifications intact.
                reader.reopen_preserving_parser()
            } else {
                LinuxReader::open(self.restore_on_panic).map(|reader| {
                    self.reader = Some(Box::new(reader));
                })
            };
            if let Err(error) = reader_result {
                let _ = terminal::disable_raw_mode();
                return Err(if resuming {
                    if is_stdin_hung_up() {
                        closed_error()
                    } else {
                        normalise_closure_error(error)
                    }
                } else {
                    error
                });
            }
        }
        if let Err(error) = execute!(self.writer, EnterAlternateScreen, Hide) {
            #[cfg(target_os = "linux")]
            if resuming && (is_closure_io_error(&error) || is_stdin_hung_up()) {
                if let Some(reader) = self.reader.as_deref_mut() {
                    reader.mark_closed();
                }
                let _ = terminal::disable_raw_mode();
                return Err(closed_error());
            }
            let _ = self.leave();
            return Err(error);
        }
        Ok(())
    }

    fn leave(&mut self) -> io::Result<()> {
        // On Linux, drain any incomplete paste/string while still in raw mode,
        // save safe unread input for in-process session carryover, then drop
        // the reader to close the descriptor and unregister SIGWINCH.
        #[cfg(target_os = "linux")]
        if let Some(reader) = self.reader.take() {
            reader.finish_session(SHUTDOWN_DRAIN_LIMIT);
        }
        // Try every step, even when an earlier one fails. Mouse capture is
        // always switched off, because the panic hook cannot know if it was on.
        let mouse = execute!(self.writer, DisableMouseCapture);
        let screen = execute!(
            self.writer,
            SetAttribute(Attribute::Reset),
            Show,
            LeaveAlternateScreen
        );
        let raw = terminal::disable_raw_mode();
        mouse.and(screen).and(raw)
    }

    fn restores_on_panic(&self) -> bool {
        self.restore_on_panic
    }

    fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
        if self.pending.is_some() {
            return Ok(true);
        }
        #[cfg(target_os = "linux")]
        {
            self.ensure_reader()?.poll_event(timeout)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.pending = wait_for_event(timeout, event::poll, event::read)?;
            Ok(self.pending.is_some())
        }
    }

    fn read_event(&mut self) -> io::Result<Event> {
        if let Some(event) = self.pending.take() {
            return Ok(event);
        }
        #[cfg(target_os = "linux")]
        {
            self.ensure_reader()?.read_event()
        }
        #[cfg(not(target_os = "linux"))]
        loop {
            if let Some(event) = map_event(event::read()?) {
                return Ok(event);
            }
        }
    }
}

/// Wait for an event Bruiser reports, skipping the others.
///
/// Skipped events do not extend the wait. Once `timeout` has passed, one more
/// skipped event ends it, even if others are queued. They stay queued for the
/// next call.
#[cfg(any(not(target_os = "linux"), test))]
fn wait_for_event(
    timeout: Duration,
    mut poll: impl FnMut(Duration) -> io::Result<bool>,
    mut read: impl FnMut() -> io::Result<CrosstermEvent>,
) -> io::Result<Option<Event>> {
    let start = Instant::now();
    while poll(timeout.saturating_sub(start.elapsed()))? {
        if let Some(event) = map_event(read()?) {
            return Ok(Some(event));
        }
        if start.elapsed() >= timeout {
            break;
        }
    }
    Ok(None)
}

#[cfg(any(not(target_os = "linux"), test))]
fn map_event(event: CrosstermEvent) -> Option<Event> {
    match event {
        CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
            Some(Event::Key(KeyEvent {
                code: map_key(key.code)?,
                modifiers: map_modifiers(key.modifiers),
            }))
        }
        CrosstermEvent::Mouse(mouse) => Some(Event::Mouse(MouseEvent {
            kind: map_mouse(mouse.kind),
            x: mouse.column,
            y: mouse.row,
            modifiers: map_modifiers(mouse.modifiers),
        })),
        CrosstermEvent::Resize(width, height) => Some(Event::Resize { width, height }),
        _ => None,
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn map_modifiers(modifiers: event::KeyModifiers) -> KeyModifiers {
    KeyModifiers {
        shift: modifiers.contains(event::KeyModifiers::SHIFT),
        ctrl: modifiers.contains(event::KeyModifiers::CONTROL),
        alt: modifiers.contains(event::KeyModifiers::ALT),
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn map_mouse(kind: CrosstermMouse) -> MouseEventKind {
    match kind {
        CrosstermMouse::Down(button) => MouseEventKind::Press(map_button(button)),
        CrosstermMouse::Up(button) => MouseEventKind::Release(map_button(button)),
        CrosstermMouse::Drag(button) => MouseEventKind::Drag(map_button(button)),
        CrosstermMouse::Moved => MouseEventKind::Move,
        CrosstermMouse::ScrollUp => MouseEventKind::ScrollUp,
        CrosstermMouse::ScrollDown => MouseEventKind::ScrollDown,
        CrosstermMouse::ScrollLeft => MouseEventKind::ScrollLeft,
        CrosstermMouse::ScrollRight => MouseEventKind::ScrollRight,
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn map_button(button: event::MouseButton) -> MouseButton {
    match button {
        event::MouseButton::Left => MouseButton::Left,
        event::MouseButton::Middle => MouseButton::Middle,
        event::MouseButton::Right => MouseButton::Right,
    }
}

fn write_style<W: Write>(writer: &mut W, style: Style) -> io::Result<()> {
    queue!(writer, SetAttribute(Attribute::Reset))?;
    if style.fg != Color::Reset {
        queue!(writer, SetForegroundColor(map_color(style.fg)))?;
    }
    if style.bg != Color::Reset {
        queue!(writer, SetBackgroundColor(map_color(style.bg)))?;
    }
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

#[cfg(any(not(target_os = "linux"), test))]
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
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;
    use crate::buffer::Buffer;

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
    fn crossterm_backend_stays_small_on_the_stack() {
        assert!(
            std::mem::size_of::<CrosstermBackend<io::Stdout>>() <= 256,
            "CrosstermBackend<Stdout> is {} bytes (LinuxReader should be boxed)",
            std::mem::size_of::<CrosstermBackend<io::Stdout>>()
        );
    }

    fn drawn(old: &Buffer, new: &Buffer) -> String {
        let mut backend = CrosstermBackend::new(Vec::new());
        backend.draw(&new.runs_since(old)).unwrap();
        String::from_utf8(backend.writer).unwrap()
    }

    fn line(text: &str, style: Style) -> Buffer {
        let mut buffer = Buffer::empty(8, 1);
        buffer.set_string(0, 0, text, style);
        buffer
    }

    #[test]
    fn draw_writes_cells_and_resets_style() {
        let output = drawn(&Buffer::empty(8, 1), &line("AB", Style::new().bold()));
        assert_eq!(output, "\u{1b}[1;1H\u{1b}[0m\u{1b}[1mAB\u{1b}[0m");
    }

    #[test]
    fn unchanged_cells_write_nothing() {
        let buffer = line("A日", Style::new().bold());
        assert_eq!(drawn(&buffer, &buffer), "");
    }

    #[test]
    fn only_the_changed_cell_is_written() {
        let plain = Style::default();
        assert_eq!(
            drawn(&line("abcd", plain), &line("abXd", plain)),
            "\u{1b}[1;3HX"
        );
    }

    #[test]
    fn a_style_does_not_leak_into_the_next_cell() {
        let mut buffer = line("AB", Style::new().fg(Color::Indexed(9)).underline());
        buffer.set_string(1, 0, "B", Style::default());
        assert_eq!(
            drawn(&Buffer::empty(8, 1), &buffer),
            "\u{1b}[1;1H\u{1b}[0m\u{1b}[38;5;9m\u{1b}[4mA\u{1b}[0mB"
        );
    }

    #[test]
    fn position_is_stated_again_after_wide_characters() {
        let plain = Style::default();
        assert_eq!(
            drawn(&Buffer::empty(8, 1), &line("日a", plain)),
            "\u{1b}[1;1H日\u{1b}[1;3Ha"
        );
    }

    #[test]
    fn a_joined_emoji_blanks_both_columns_first() {
        let plain = Style::default();
        assert_eq!(
            drawn(&line("ab", plain), &line("❤\u{fe0f}", plain)),
            "\u{1b}[1;1H  \u{1b}[1;1H❤\u{fe0f}"
        );
    }

    #[test]
    fn clear_resets_the_style_first() {
        let mut backend = CrosstermBackend::new(Vec::new());
        backend.clear().unwrap();
        assert_eq!(backend.writer, b"\x1b[0m\x1b[2J");
    }

    #[test]
    fn random_frames_look_the_same_as_full_repaints() {
        const SYMBOLS: [&str; 8] = ["a", "b", " ", "日", "本", "e\u{301}", "é", "🙂"];
        let styles = [
            Style::default(),
            Style::new().bold().fg(Color::Red),
            Style::new().bg(Color::Rgb(1, 2, 3)),
        ];
        // A small fixed-seed generator, so a failure repeats.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit as u64) as usize
        };
        let mut shown = Buffer::empty(9, 3);
        let mut screen = Screen::new(9, 3);
        for frame in 0..2000 {
            // Mostly small edits, sometimes a new picture.
            let mut next = if random(5) == 0 {
                Buffer::empty(9, 3)
            } else {
                shown.clone()
            };
            for _ in 0..random(6) {
                let (x, y) = (random(9) as u16, random(3) as u16);
                next.set_string(x, y, SYMBOLS[random(8)], styles[random(3)]);
            }
            screen.feed(&drawn(&shown, &next));
            let mut full = Screen::new(9, 3);
            full.feed(&drawn(&Buffer::empty(9, 3), &next));
            assert_eq!(screen.cells, full.cells, "frame {frame}");
            shown = next;
        }
    }

    /// A tiny terminal: enough to check what our own output would show.
    /// As in real ones, writing over half a wide character blanks the rest.
    struct Screen {
        width: usize,
        cells: Vec<(String, String)>,
        at: usize,
        style: String,
    }

    impl Screen {
        fn new(width: usize, height: usize) -> Self {
            Self {
                width,
                cells: vec![(" ".into(), String::new()); width * height],
                at: 0,
                style: String::new(),
            }
        }

        fn feed(&mut self, output: &str) {
            let mut rest = output;
            while let Some(c) = rest.chars().next() {
                if let Some(sequence) = rest.strip_prefix("\u{1b}[") {
                    let end = sequence.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                    let body = &sequence[..end];
                    match &sequence[end..=end] {
                        "H" => {
                            let (y, x) = body.split_once(';').unwrap();
                            let (y, x): (usize, usize) = (y.parse().unwrap(), x.parse().unwrap());
                            self.at = (y - 1) * self.width + x - 1;
                        }
                        "m" if body == "0" => self.style.clear(),
                        "m" => self.style = format!("{};{body}", self.style),
                        other => panic!("unexpected sequence {other}"),
                    }
                    rest = &sequence[end + 1..];
                    continue;
                }
                self.print(c);
                rest = &rest[c.len_utf8()..];
            }
        }

        fn print(&mut self, c: char) {
            match unicode_width::UnicodeWidthChar::width(c).unwrap() {
                0 => {
                    let mut lead = self.at - 1;
                    if self.cells[lead].0.is_empty() {
                        lead -= 1;
                    }
                    self.cells[lead].0.push(c);
                }
                width => {
                    for at in self.at..self.at + width {
                        self.break_wide(at);
                        self.cells[at] = (String::new(), self.style.clone());
                    }
                    self.cells[self.at].0.push(c);
                    self.at += width;
                }
            }
        }

        fn break_wide(&mut self, at: usize) {
            if self.cells[at].0.is_empty() {
                self.cells[at - 1].0 = " ".into();
            }
            if self.cells.get(at + 1).is_some_and(|c| c.0.is_empty()) {
                self.cells[at + 1].0 = " ".into();
            }
        }
    }

    fn key(kind: KeyEventKind) -> CrosstermEvent {
        CrosstermEvent::Key(event::KeyEvent::new_with_kind(
            CrosstermKey::Char('a'),
            event::KeyModifiers::ALT,
            kind,
        ))
    }

    #[test]
    fn polling_skips_events_bruiser_does_not_report() {
        let queue = RefCell::new(VecDeque::from([
            CrosstermEvent::FocusGained,
            key(KeyEventKind::Release),
            key(KeyEventKind::Press),
        ]));
        let wait = |timeout| {
            wait_for_event(
                timeout,
                |_| Ok(!queue.borrow().is_empty()),
                || Ok(queue.borrow_mut().pop_front().unwrap()),
            )
            .unwrap()
        };
        // With no time to wait, each call looks at one event and loses nothing.
        assert_eq!(wait(Duration::ZERO), None);
        assert_eq!(queue.borrow().len(), 2);
        let Some(Event::Key(key)) = wait(Duration::from_secs(5)) else {
            panic!("the key press should be found");
        };
        assert_eq!(key.code, KeyCode::Char('a'));
        assert!(key.modifiers.alt);
    }

    #[test]
    fn skipped_events_do_not_extend_the_timeout() {
        let timeout = Duration::from_millis(40);
        let mut waits = Vec::new();
        // An ignored event arrives every 15 ms, for as long as anyone waits.
        let event = wait_for_event(
            timeout,
            |wait| {
                waits.push(wait);
                std::thread::sleep(wait.min(Duration::from_millis(15)));
                Ok(wait > Duration::from_millis(15))
            },
            || Ok(CrosstermEvent::FocusLost),
        );
        assert_eq!(event.unwrap(), None);
        assert!(waits[0] <= timeout);
        assert!(waits.windows(2).all(|pair| pair[1] < pair[0]));
        assert!(waits.len() <= 3, "waited {waits:?}");
    }

    #[test]
    fn an_endless_queue_of_skipped_events_does_not_extend_the_timeout() {
        for timeout in [Duration::ZERO, Duration::from_millis(30)] {
            let start = Instant::now();
            let event = wait_for_event(
                timeout,
                |_| Ok(true),
                || {
                    // Far past any timeout here: fail instead of hanging.
                    assert!(start.elapsed() < Duration::from_secs(2), "still polling");
                    Ok(CrosstermEvent::FocusGained)
                },
            );
            assert_eq!(event.unwrap(), None);
            assert!(start.elapsed() >= timeout);
        }
    }

    #[test]
    fn a_polled_event_is_kept_for_reading() {
        let mut backend = CrosstermBackend::new(Vec::new());
        let resize = Event::Resize {
            width: 3,
            height: 2,
        };
        backend.pending = Some(resize.clone());
        assert!(backend.poll_event(Duration::ZERO).unwrap());
        assert!(backend.poll_event(Duration::ZERO).unwrap());
        assert_eq!(backend.read_event().unwrap(), resize);
        assert_eq!(backend.pending, None);
    }

    #[test]
    fn mouse_events_use_bruiser_types() {
        let mouse = |kind| {
            map_event(CrosstermEvent::Mouse(event::MouseEvent {
                kind,
                column: 300,
                row: 7,
                modifiers: event::KeyModifiers::CONTROL,
            }))
        };
        let expected = |kind| {
            Some(Event::Mouse(MouseEvent {
                kind,
                x: 300,
                y: 7,
                modifiers: KeyModifiers::ctrl(),
            }))
        };
        for (from, to) in [
            (
                CrosstermMouse::Down(event::MouseButton::Left),
                MouseEventKind::Press(MouseButton::Left),
            ),
            (
                CrosstermMouse::Up(event::MouseButton::Right),
                MouseEventKind::Release(MouseButton::Right),
            ),
            (
                CrosstermMouse::Drag(event::MouseButton::Middle),
                MouseEventKind::Drag(MouseButton::Middle),
            ),
            (CrosstermMouse::Moved, MouseEventKind::Move),
            (CrosstermMouse::ScrollUp, MouseEventKind::ScrollUp),
            (CrosstermMouse::ScrollDown, MouseEventKind::ScrollDown),
            (CrosstermMouse::ScrollLeft, MouseEventKind::ScrollLeft),
            (CrosstermMouse::ScrollRight, MouseEventKind::ScrollRight),
        ] {
            assert_eq!(mouse(from), expected(to));
        }
    }

    #[test]
    fn leaving_always_stops_the_mouse_and_shows_the_cursor() {
        let mut backend = CrosstermBackend::new(Vec::new());
        // Raw mode was never on, so only the written part matters here.
        let _ = backend.leave();
        let output = String::from_utf8(backend.writer).unwrap();
        for sequence in ["[?1000l", "[?1003l", "[?1006l", "[0m", "[?25h", "[?1049l"] {
            assert!(output.contains(sequence), "missing {sequence}");
        }
    }
}
