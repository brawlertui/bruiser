use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use crate::buffer::Buffer;
use crate::event::Event;

/// A place Bruiser can draw and read events.
pub trait Backend {
    fn size(&mut self) -> io::Result<(u16, u16)>;
    fn draw(&mut self, buffer: &Buffer) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    /// Prepare the backend for drawing.
    ///
    /// If this fails, the backend must restore any partial setup itself.
    /// [`Terminal`](crate::Terminal) will not call [`Backend::leave`] after a
    /// failed `enter`.
    fn enter(&mut self) -> io::Result<()>;
    fn leave(&mut self) -> io::Result<()>;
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
    width: u16,
    height: u16,
    buffer: Buffer,
    events: VecDeque<Event>,
    entered: bool,
}

impl TestBackend {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            buffer: Buffer::empty(width, height),
            events: VecDeque::new(),
            entered: false,
        }
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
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
        Ok((self.width, self.height))
    }

    fn draw(&mut self, buffer: &Buffer) -> io::Result<()> {
        self.buffer = buffer.clone();
        self.width = buffer.width();
        self.height = buffer.height();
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
    fn test_backend_records_the_drawn_buffer() {
        let mut backend = TestBackend::new(4, 1);
        backend.enter().unwrap();
        assert!(backend.entered());
        let mut buffer = Buffer::empty(4, 1);
        buffer.set_string(0, 0, "Hi", Style::default());
        backend.draw(&buffer).unwrap();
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
