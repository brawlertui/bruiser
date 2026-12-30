use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, TryLockError};
use std::thread::{self, ThreadId};
use std::time::Duration;

use crate::backend::{Backend, TestBackend};
use crate::buffer::Buffer;
use crate::crossterm::CrosstermBackend;
use crate::event::Event;
use crate::layout::Rect;
use crate::widget::Widget;

static STDOUT_SESSION: AtomicBool = AtomicBool::new(false);
static SESSION_OWNER: Mutex<Option<ThreadId>> = Mutex::new(None);

/// Immediate-mode terminal session.
pub struct Terminal<B: Backend> {
    backend: B,
    buffer: Buffer,
    entered: bool,
    restore_on_panic: bool,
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
        let restore_on_panic = backend.restores_on_panic();
        if restore_on_panic {
            if !acquire_stdout_session() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "a Bruiser terminal session is already active",
                ));
            }
            install_panic_hook();
        }

        if let Err(error) = backend.enter() {
            if restore_on_panic {
                release_stdout_session();
            }
            return Err(error);
        }

        let (width, height) = match backend.size() {
            Ok(size) => size,
            Err(error) => {
                let _ = backend.leave();
                if restore_on_panic {
                    release_stdout_session();
                }
                return Err(error);
            }
        };
        Ok(Self {
            backend,
            buffer: Buffer::empty(width, height),
            entered: true,
            restore_on_panic,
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
            if self.restore_on_panic {
                release_stdout_session();
            }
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

fn acquire_stdout_session() -> bool {
    if STDOUT_SESSION
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return false;
    }
    *session_owner() = Some(thread::current().id());
    true
}

fn release_stdout_session() {
    *session_owner() = None;
    STDOUT_SESSION.store(false, Ordering::SeqCst);
}

fn session_owner() -> std::sync::MutexGuard<'static, Option<ThreadId>> {
    SESSION_OWNER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn session_owned_by_current_thread() -> bool {
    let owner = match SESSION_OWNER.try_lock() {
        Ok(guard) => *guard,
        Err(TryLockError::Poisoned(poisoned)) => *poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    owner == Some(thread::current().id())
}

fn install_panic_hook() {
    static HOOK_SET: AtomicBool = AtomicBool::new(false);
    if HOOK_SET.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        // Restore only when the thread that owns the session panics. An
        // unrelated thread must not leave the terminal or free the session,
        // or a second stdout session could start while the first is still live.
        if STDOUT_SESSION.load(Ordering::SeqCst) && session_owned_by_current_thread() {
            let _ = CrosstermBackend::stdout().leave();
        }
        previous(info);
    }));
}

#[cfg(test)]
fn stdout_session_is_held() -> bool {
    STDOUT_SESSION.load(Ordering::SeqCst)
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
    use crate::backend::Backend;
    use crate::buffer::Buffer;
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

    #[test]
    fn custom_backends_can_run_together() {
        let first = Terminal::test(2, 2).unwrap();
        let second = Terminal::test(3, 1).unwrap();
        assert!(first.backend().entered());
        assert!(second.backend().entered());
        drop(first);
        assert!(second.backend().entered());
        drop(second);
    }

    #[test]
    fn unrelated_thread_panic_keeps_stdout_session_ownership() {
        let _guard = session_test_guard();
        let first = Terminal::with_backend(SessionBackend::new()).unwrap();
        assert!(stdout_session_is_held());

        let panicked =
            std::thread::spawn(|| std::panic::catch_unwind(|| panic!("unrelated thread")).is_err())
                .join()
                .unwrap();
        assert!(panicked);
        assert!(stdout_session_is_held());

        match Terminal::with_backend(SessionBackend::new()) {
            Ok(_) => panic!("an unrelated panic must not allow a second stdout session"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
        }
        assert!(first.backend().entered());
        drop(first);
        assert!(!stdout_session_is_held());
    }

    #[test]
    fn dropping_the_owner_releases_the_stdout_session() {
        let _guard = session_test_guard();
        let first = Terminal::with_backend(SessionBackend::new()).unwrap();
        assert!(stdout_session_is_held());
        drop(first);
        assert!(!stdout_session_is_held());
        let second = Terminal::with_backend(SessionBackend::new()).unwrap();
        assert!(second.backend().entered());
        drop(second);
        assert!(!stdout_session_is_held());
    }

    fn session_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct SessionBackend {
        entered: bool,
    }

    impl SessionBackend {
        fn new() -> Self {
            Self { entered: false }
        }

        fn entered(&self) -> bool {
            self.entered
        }
    }

    impl Backend for SessionBackend {
        fn size(&mut self) -> io::Result<(u16, u16)> {
            Ok((4, 2))
        }

        fn draw(&mut self, _buffer: &Buffer) -> io::Result<()> {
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
            Ok(false)
        }

        fn read_event(&mut self) -> io::Result<Event> {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "no event"))
        }

        fn restores_on_panic(&self) -> bool {
            true
        }
    }

    #[test]
    fn failed_enter_does_not_leave_the_backend() {
        let backend = FaultBackend::fail_enter();
        let left = backend.left.clone();
        match Terminal::with_backend(backend) {
            Ok(_) => panic!("enter failure should not open a terminal"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::InvalidInput),
        }
        assert!(!left.get());
    }

    #[test]
    fn failed_size_leaves_the_backend() {
        let backend = FaultBackend::fail_size();
        let entered_once = backend.entered_once.clone();
        let entered = backend.entered.clone();
        let left = backend.left.clone();
        match Terminal::with_backend(backend) {
            Ok(_) => panic!("size failure should not open a terminal"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::InvalidInput),
        }
        assert!(entered_once.get());
        assert!(left.get());
        assert!(!entered.get());
    }

    struct FaultBackend {
        fail_enter: bool,
        fail_size: bool,
        entered: std::rc::Rc<std::cell::Cell<bool>>,
        entered_once: std::rc::Rc<std::cell::Cell<bool>>,
        left: std::rc::Rc<std::cell::Cell<bool>>,
    }

    impl FaultBackend {
        fn fail_enter() -> Self {
            Self {
                fail_enter: true,
                fail_size: false,
                entered: std::rc::Rc::new(std::cell::Cell::new(false)),
                entered_once: std::rc::Rc::new(std::cell::Cell::new(false)),
                left: std::rc::Rc::new(std::cell::Cell::new(false)),
            }
        }

        fn fail_size() -> Self {
            Self {
                fail_enter: false,
                fail_size: true,
                entered: std::rc::Rc::new(std::cell::Cell::new(false)),
                entered_once: std::rc::Rc::new(std::cell::Cell::new(false)),
                left: std::rc::Rc::new(std::cell::Cell::new(false)),
            }
        }
    }

    impl Backend for FaultBackend {
        fn size(&mut self) -> io::Result<(u16, u16)> {
            if self.fail_size {
                Err(io::Error::new(io::ErrorKind::InvalidInput, "size failed"))
            } else {
                Ok((2, 2))
            }
        }

        fn draw(&mut self, _buffer: &Buffer) -> io::Result<()> {
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn enter(&mut self) -> io::Result<()> {
            if self.fail_enter {
                Err(io::Error::new(io::ErrorKind::InvalidInput, "enter failed"))
            } else {
                self.entered.set(true);
                self.entered_once.set(true);
                Ok(())
            }
        }

        fn leave(&mut self) -> io::Result<()> {
            self.left.set(true);
            self.entered.set(false);
            Ok(())
        }

        fn poll_event(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(false)
        }

        fn read_event(&mut self) -> io::Result<Event> {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "no event"))
        }
    }
}
