use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::backend::{Backend, TestBackend};
use crate::buffer::Buffer;
use crate::crossterm::CrosstermBackend;
use crate::event::Event;
use crate::layout::Rect;
use crate::widget::Widget;

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Immediate-mode terminal session.
pub struct Terminal<B: Backend> {
    backend: B,
    buffer: Buffer,
    entered: bool,
}

/// Drawing surface for one frame.
pub struct Frame<'a> {
    buffer: &'a mut Buffer,
}

impl Frame<'_> {
    pub fn area(&self) -> Rect {
        self.buffer.area()
    }

    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.buffer
    }

    pub fn render_widget<W: Widget>(&mut self, widget: W, area: Rect) {
        widget.render(area, self.buffer);
    }
}

impl Terminal<CrosstermBackend<io::Stdout>> {
    /// Open the current terminal.
    pub fn new() -> io::Result<Self> {
        Self::with_backend(CrosstermBackend::stdout())
    }
}

impl<B: Backend> Terminal<B> {
    pub fn with_backend(mut backend: B) -> io::Result<Self> {
        install_panic_hook();
        backend.enter()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let (width, height) = match backend.size() {
            Ok(size) => size,
            Err(error) => {
                let _ = backend.leave();
                TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
                return Err(error);
            }
        };
        Ok(Self {
            backend,
            buffer: Buffer::empty(width, height),
            entered: true,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.buffer.width(), self.buffer.height())
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Draw one frame. The buffer is cleared first, so leftover cells do not remain.
    pub fn draw<F>(&mut self, draw: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        let (width, height) = self.backend.size()?;
        if width != self.buffer.width() || height != self.buffer.height() {
            self.buffer.resize(width, height);
        } else {
            self.buffer.reset();
        }
        {
            let mut frame = Frame {
                buffer: &mut self.buffer,
            };
            draw(&mut frame);
        }
        self.backend.draw(&self.buffer)?;
        self.backend.flush()
    }

    pub fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
        self.backend.poll_event(timeout)
    }

    pub fn read_event(&mut self) -> io::Result<Event> {
        self.backend.read_event()
    }

    fn restore(&mut self) {
        if self.entered {
            let _ = self.backend.leave();
            self.entered = false;
            TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        }
    }
}

impl Terminal<TestBackend> {
    pub fn test(width: u16, height: u16) -> io::Result<Self> {
        Self::with_backend(TestBackend::new(width, height))
    }
}

impl<B: Backend> Drop for Terminal<B> {
    fn drop(&mut self) {
        self.restore();
    }
}

fn install_panic_hook() {
    static HOOK_SET: AtomicBool = AtomicBool::new(false);
    if HOOK_SET.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if TERMINAL_ACTIVE.load(Ordering::SeqCst) {
            let _ = CrosstermBackend::stdout().leave();
            TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        }
        previous(info);
    }));
}

/// Run `body`, restoring the terminal even if it panics.
pub fn run<F, T>(body: F) -> io::Result<T>
where
    F: FnOnce(&mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<T>,
{
    let mut terminal = Terminal::new()?;
    let result = panic::catch_unwind(AssertUnwindSafe(|| body(&mut terminal)));
    drop(terminal);
    match result {
        Ok(value) => value,
        Err(payload) => panic::resume_unwind(payload),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, KeyCode, KeyEvent};
    use crate::style::{Color, Style};
    use crate::widget::Text;

    #[test]
    fn draw_clears_the_previous_frame() {
        let mut terminal = Terminal::test(8, 2).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Text::new("Hello"), frame.area());
            })
            .unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Text::new("Hi"), frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "H");
        assert_eq!(buffer.get(1, 0).unwrap().symbol(), "i");
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
    }

    #[test]
    fn drop_leaves_the_test_backend() {
        let terminal = Terminal::test(2, 2).unwrap();
        assert!(terminal.backend().entered());
        drop(terminal);
    }

    #[test]
    fn events_come_from_the_backend() {
        let mut terminal = Terminal::test(4, 2).unwrap();
        terminal
            .backend_mut()
            .push_event(Event::Key(KeyEvent::new(KeyCode::Char('q'))));
        assert!(terminal.poll_event(Duration::from_millis(1)).unwrap());
        assert_eq!(
            terminal.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('q')))
        );
    }

    #[test]
    fn styled_text_reaches_the_buffer() {
        let mut terminal = Terminal::test(12, 1).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    Text::new("Bruiser").style(Style::new().fg(Color::BrightCyan).bold()),
                    frame.area(),
                );
            })
            .unwrap();
        let cell = terminal.backend().buffer().get(0, 0).unwrap();
        assert_eq!(cell.symbol(), "B");
        assert_eq!(cell.style().fg, Color::BrightCyan);
        assert!(cell.style().bold);
    }
}
