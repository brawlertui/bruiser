use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use crate::buffer::Buffer;
use crate::cell::Cell;
use crate::event::Event;

/// Neighbouring cells on one row, starting at column `x`.
///
/// A run from [`Terminal`](crate::Terminal) holds whole characters: a wide
/// character's lead cell is always followed by its continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run<'a> {
    pub x: u16,
    pub y: u16,
    pub cells: &'a [Cell],
}

/// A place Bruiser can draw and read events.
///
/// Output may be queued until [`Backend::flush`]. When any drawing call fails,
/// [`Terminal`](crate::Terminal) assumes nothing about the screen, and starts
/// its next frame with [`Backend::clear`].
pub trait Backend {
    fn size(&mut self) -> io::Result<(u16, u16)>;
    /// Blank the whole screen, whatever state earlier output left behind.
    fn clear(&mut self) -> io::Result<()>;
    /// Draw the given cells and leave the rest of the screen alone.
    fn draw(&mut self, runs: &[Run<'_>]) -> io::Result<()>;
    /// Show the cursor at a column and row, or hide it.
    fn set_cursor(&mut self, position: Option<(u16, u16)>) -> io::Result<()>;
    /// Start or stop reporting mouse events. It is off after `enter`, and
    /// `leave` must turn it off.
    fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    /// Prepare the backend for drawing.
    ///
    /// If this fails, the backend must restore any partial setup itself.
    /// [`Terminal`](crate::Terminal) will not call [`Backend::leave`] after a
    /// failed `enter`.
    fn enter(&mut self) -> io::Result<()>;
    fn leave(&mut self) -> io::Result<()>;
    /// Wait up to `timeout` for an event. After `true`, `read_event` must not
    /// block.
    fn poll_event(&mut self, timeout: Duration) -> io::Result<bool>;
    fn read_event(&mut self) -> io::Result<Event>;

    /// True when a panic should restore the process terminal.
    ///
    /// The default is false. Custom backends restore themselves in
    /// [`Backend::leave`]. Only the standard-output Crossterm backend returns
    /// true.
    fn restores_on_panic(&self) -> bool {
        false
    }
}

/// In-memory backend for tests. It never touches a real terminal.
#[derive(Debug)]
pub struct TestBackend {
    buffer: Buffer,
    cursor: Option<(u16, u16)>,
    mouse_capture: bool,
    events: VecDeque<Event>,
    entered: bool,
}

impl TestBackend {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            buffer: Buffer::empty(width, height),
            cursor: None,
            mouse_capture: false,
            events: VecDeque::new(),
            entered: false,
        }
    }

    /// What the screen shows.
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Where the cursor is, or `None` while it is hidden.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        self.cursor
    }

    pub fn mouse_capture(&self) -> bool {
        self.mouse_capture
    }

    /// Change the screen size. This does not queue a resize event.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.buffer.resize(width, height);
    }

    pub fn push_event(&mut self, event: Event) {
        self.events.push_back(event);
    }

    pub fn entered(&self) -> bool {
        self.entered
    }
}

impl Backend for TestBackend {
    fn size(&mut self) -> io::Result<(u16, u16)> {
        Ok((self.buffer.width(), self.buffer.height()))
    }

    fn clear(&mut self) -> io::Result<()> {
        self.buffer.reset();
        Ok(())
    }

    fn draw(&mut self, runs: &[Run<'_>]) -> io::Result<()> {
        for run in runs {
            self.buffer.apply(run);
        }
        Ok(())
    }

    fn set_cursor(&mut self, position: Option<(u16, u16)>) -> io::Result<()> {
        self.cursor = position;
        Ok(())
    }

    fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        self.mouse_capture = enabled;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn enter(&mut self) -> io::Result<()> {
        self.entered = true;
        Ok(())
    }

    fn leave(&mut self) -> io::Result<()> {
        self.entered = false;
        self.mouse_capture = false;
        Ok(())
    }

    fn poll_event(&mut self, _timeout: Duration) -> io::Result<bool> {
        Ok(!self.events.is_empty())
    }

    fn read_event(&mut self) -> io::Result<Event> {
        self.events
            .pop_front()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "no test event queued"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, KeyCode, KeyEvent};
    use crate::style::Style;

    #[test]
    fn test_backend_records_the_drawn_cells() {
        let mut backend = TestBackend::new(4, 1);
        backend.enter().unwrap();
        assert!(backend.entered());
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "Hi", Style::default());
        let blank = Buffer::empty(4, 1);
        backend.draw(&buffer.runs_since(&blank)).unwrap();
        backend.flush().unwrap();
        assert_eq!(backend.buffer().get(0, 0).unwrap().symbol(), "H");
        backend.leave().unwrap();
        assert!(!backend.entered());
    }

    #[test]
    fn test_backend_returns_queued_events() {
        let mut backend = TestBackend::new(2, 2);
        backend.push_event(Event::Key(KeyEvent::new(KeyCode::Char('q'))));
        assert!(backend.poll_event(Duration::from_millis(1)).unwrap());
        assert_eq!(
            backend.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('q')))
        );
        assert!(!backend.poll_event(Duration::from_millis(1)).unwrap());
    }
}
