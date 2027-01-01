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

/// True after the panic hook has restored the terminal of the live session.
static LEFT_BY_PANIC: AtomicBool = AtomicBool::new(false);

/// Immediate-mode terminal session.
///
/// Each frame is drawn in full into a blank buffer, then compared with the
/// frame on screen. Only the cells that differ are sent to the backend.
pub struct Terminal<B: Backend> {
    backend: B,
    /// The frame being drawn.
    next: Buffer,
    /// The frame on screen, unless `stale`.
    shown: Buffer,
    /// The cursor on screen, unless `stale`.
    cursor: Option<(u16, u16)>,
    /// The screen may not match `shown` and `cursor`, so clear it and repaint.
    stale: bool,
    mouse_capture: bool,
    entered: bool,
    restore_on_panic: bool,
}

/// Drawing surface for one frame.
pub struct Frame<'a> {
    buffer: &'a mut Buffer,
    cursor: Option<(u16, u16)>,
}

impl Frame<'_> {
    pub fn area(&self) -> Rect {
        self.buffer.area()
    }

    /// The buffer to draw into. Its size must not change: see
    /// [`Terminal::draw`].
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.buffer
    }

    pub fn render_widget<W: Widget>(&mut self, widget: W, area: Rect) {
        widget.render(area, self.buffer);
    }

    /// Show the cursor at a column and row in this frame.
    ///
    /// The cursor is hidden in a frame that does not ask for it, or asks for a
    /// place outside the frame.
    pub fn set_cursor(&mut self, x: u16, y: u16) {
        self.cursor = self.area().contains(x, y).then_some((x, y));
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
            next: Buffer::empty(width, height),
            shown: Buffer::empty(width, height),
            cursor: None,
            stale: true,
            mouse_capture: false,
            entered: true,
            restore_on_panic,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.shown.width(), self.shown.height())
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// The backend itself. After writing to the screen through it, call
    /// [`Terminal::invalidate`].
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Draw one frame.
    ///
    /// The frame starts blank, so leftover cells do not remain. A frame equal to
    /// the one on screen sends nothing. If this fails, the next frame clears the
    /// screen and repaints all of it.
    ///
    /// The callback must leave the frame's buffer at the size it was given.
    /// Otherwise this returns [`io::ErrorKind::InvalidInput`] and sends nothing.
    pub fn draw<F>(&mut self, draw: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        self.resume_after_panic()?;
        let (width, height) = self.backend.size()?;
        if (width, height) != self.size() {
            self.shown.resize(width, height);
            self.stale = true;
        }
        if self.next.area() == self.shown.area() {
            self.next.reset();
        } else {
            self.next.resize(width, height);
        }
        let mut frame = Frame {
            buffer: &mut self.next,
            cursor: None,
        };
        draw(&mut frame);
        let cursor = frame.cursor;
        // Safe code can resize or replace the buffer it is lent.
        if self.next.area() != self.shown.area() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the frame's buffer changed size while drawing",
            ));
        }
        // The callback may have caught a panic that restored the terminal.
        self.resume_after_panic()?;

        let repaint = self.stale;
        // Until the flush succeeds, there is no telling what the screen shows.
        self.stale = true;
        if repaint {
            self.backend.clear()?;
            self.shown.reset();
        }
        let runs = self.next.runs_since(&self.shown);
        // Hide the cursor while cells are drawn, so it is not seen running about.
        let mut cursor_now = self.cursor;
        if repaint || (cursor_now.is_some() && !runs.is_empty()) {
            self.backend.set_cursor(None)?;
            cursor_now = None;
        }
        if !runs.is_empty() {
            self.backend.draw(&runs)?;
        }
        if cursor != cursor_now {
            self.backend.set_cursor(cursor)?;
        }
        if repaint || !runs.is_empty() || cursor != self.cursor {
            self.backend.flush()?;
        }
        std::mem::swap(&mut self.shown, &mut self.next);
        self.cursor = cursor;
        self.stale = false;
        Ok(())
    }

    /// Clear the screen and repaint all of it in the next frame.
    ///
    /// Use this when something other than Bruiser has written to the screen.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    /// Start or stop receiving [`Event::Mouse`]. It is off to begin with.
    ///
    /// While it is on, most terminals only select text with Shift held.
    pub fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        self.resume_after_panic()?;
        self.backend.set_mouse_capture(enabled)?;
        self.mouse_capture = enabled;
        Ok(())
    }

    /// Wait up to `timeout` for an event. After `true`,
    /// [`Terminal::read_event`] returns at once.
    pub fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
        self.resume_after_panic()?;
        self.backend.poll_event(timeout)
    }

    /// Wait for the next event.
    pub fn read_event(&mut self) -> io::Result<Event> {
        self.resume_after_panic()?;
        let event = self.backend.read_event()?;
        if matches!(event, Event::Resize { .. }) {
            // The window may be back at its old size already, but the terminal
            // could have dropped or moved text on the way.
            self.stale = true;
        }
        Ok(event)
    }

    /// Set the terminal up again if a panic restored it and the application
    /// caught that panic.
    fn resume_after_panic(&mut self) -> io::Result<()> {
        if self.restore_on_panic && LEFT_BY_PANIC.load(Ordering::SeqCst) {
            self.backend.enter()?;
            LEFT_BY_PANIC.store(false, Ordering::SeqCst);
            self.stale = true;
            if self.mouse_capture {
                self.backend.set_mouse_capture(true)?;
            }
        }
        Ok(())
    }

    fn restore(&mut self) {
        if self.entered {
            // The panic hook may have done this already. Leaving twice can move
            // the shell's cursor over the panic message.
            if !(self.restore_on_panic && LEFT_BY_PANIC.load(Ordering::SeqCst)) {
                let _ = self.backend.leave();
            }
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
    LEFT_BY_PANIC.store(false, Ordering::SeqCst);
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
        if STDOUT_SESSION.load(Ordering::SeqCst)
            && session_owned_by_current_thread()
            && !LEFT_BY_PANIC.load(Ordering::SeqCst)
            && CrosstermBackend::stdout().leave_for_panic().is_ok()
        {
            LEFT_BY_PANIC.store(true, Ordering::SeqCst);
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
    use crate::backend::{Backend, Run};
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

        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn draw(&mut self, _runs: &[Run<'_>]) -> io::Result<()> {
            Ok(())
        }

        fn set_cursor(&mut self, _position: Option<(u16, u16)>) -> io::Result<()> {
            Ok(())
        }

        fn set_mouse_capture(&mut self, _enabled: bool) -> io::Result<()> {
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

        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn draw(&mut self, _runs: &[Run<'_>]) -> io::Result<()> {
            Ok(())
        }

        fn set_cursor(&mut self, _position: Option<(u16, u16)>) -> io::Result<()> {
            Ok(())
        }

        fn set_mouse_capture(&mut self, _enabled: bool) -> io::Result<()> {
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

    /// Records calls, and fails the one named in `fail`.
    struct Recorder {
        screen: TestBackend,
        calls: Vec<String>,
        fail: Option<&'static str>,
    }

    impl Recorder {
        fn terminal(width: u16, height: u16) -> Terminal<Self> {
            Terminal::with_backend(Self {
                screen: TestBackend::new(width, height),
                calls: Vec::new(),
                fail: None,
            })
            .unwrap()
        }

        fn call(&mut self, name: &str, detail: String) -> io::Result<()> {
            self.calls.push(format!("{name}{detail}"));
            if self.fail == Some(name) {
                return Err(io::Error::other(format!("{name} failed")));
            }
            Ok(())
        }
    }

    impl Backend for Recorder {
        fn size(&mut self) -> io::Result<(u16, u16)> {
            self.screen.size()
        }

        fn clear(&mut self) -> io::Result<()> {
            self.call("clear", String::new())?;
            self.screen.clear()
        }

        fn draw(&mut self, runs: &[Run<'_>]) -> io::Result<()> {
            // Like a real terminal, a failed draw may get part of the way.
            self.screen.draw(&runs[..1])?;
            let cells: usize = runs.iter().map(|run| run.cells.len()).sum();
            self.call("draw", format!(" {cells}"))?;
            self.screen.draw(runs)
        }

        fn set_cursor(&mut self, position: Option<(u16, u16)>) -> io::Result<()> {
            self.call("cursor", format!(" {position:?}"))?;
            self.screen.set_cursor(position)
        }

        fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
            self.call("mouse", format!(" {enabled}"))?;
            self.screen.set_mouse_capture(enabled)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.call("flush", String::new())
        }

        fn enter(&mut self) -> io::Result<()> {
            self.screen.enter()
        }

        fn leave(&mut self) -> io::Result<()> {
            self.screen.leave()
        }

        fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
            self.screen.poll_event(timeout)
        }

        fn read_event(&mut self) -> io::Result<Event> {
            self.screen.read_event()
        }
    }

    /// Draw `text`, and return the calls that reached the backend.
    fn show(
        terminal: &mut Terminal<Recorder>,
        text: &str,
        cursor: Option<(u16, u16)>,
    ) -> io::Result<Vec<String>> {
        terminal.backend_mut().calls.clear();
        terminal.draw(|frame| {
            frame.render_widget(Text::new(text), frame.area());
            if let Some((x, y)) = cursor {
                frame.set_cursor(x, y);
            }
        })?;
        Ok(std::mem::take(&mut terminal.backend_mut().calls))
    }

    #[test]
    fn an_unchanged_frame_sends_nothing() {
        let mut terminal = Recorder::terminal(8, 2);
        assert_eq!(
            show(&mut terminal, "A日", Some((3, 0))).unwrap(),
            [
                "clear",
                "cursor None",
                "draw 3",
                "cursor Some((3, 0))",
                "flush"
            ]
        );
        for _ in 0..3 {
            assert!(show(&mut terminal, "A日", Some((3, 0))).unwrap().is_empty());
        }
    }

    #[test]
    fn a_small_change_sends_only_that_cell() {
        let mut terminal = Recorder::terminal(8, 2);
        show(&mut terminal, "abcd", None).unwrap();
        assert_eq!(
            show(&mut terminal, "abXd", None).unwrap(),
            ["draw 1", "flush"]
        );
        // Two buffers alternate, so check the frame after the swap too.
        assert_eq!(
            show(&mut terminal, "abcd", None).unwrap(),
            ["draw 1", "flush"]
        );
    }

    #[test]
    fn moving_the_cursor_sends_no_cells() {
        let mut terminal = Recorder::terminal(4, 2);
        show(&mut terminal, "ab", Some((0, 0))).unwrap();
        assert_eq!(
            show(&mut terminal, "ab", Some((1, 1))).unwrap(),
            ["cursor Some((1, 1))", "flush"]
        );
        assert_eq!(
            show(&mut terminal, "ab", None).unwrap(),
            ["cursor None", "flush"]
        );
    }

    #[test]
    fn the_cursor_returns_after_cells_are_drawn() {
        let mut terminal = Recorder::terminal(4, 1);
        show(&mut terminal, "ab", Some((1, 0))).unwrap();
        assert_eq!(
            show(&mut terminal, "xb", Some((1, 0))).unwrap(),
            ["cursor None", "draw 1", "cursor Some((1, 0))", "flush"]
        );
    }

    #[test]
    fn a_cursor_outside_the_frame_is_hidden() {
        let mut terminal = Recorder::terminal(4, 2);
        show(&mut terminal, "", Some((3, 1))).unwrap();
        assert_eq!(terminal.backend().screen.cursor(), Some((3, 1)));
        for outside in [(4, 0), (0, 2), (u16::MAX, u16::MAX)] {
            show(&mut terminal, "", Some(outside)).unwrap();
            assert_eq!(terminal.backend().screen.cursor(), None);
        }
    }

    #[test]
    fn any_failed_step_makes_the_next_frame_repaint() {
        for step in ["clear", "cursor", "draw", "flush"] {
            let mut terminal = Recorder::terminal(6, 1);
            show(&mut terminal, "ab日", Some((0, 0))).unwrap();
            if step == "clear" {
                terminal.invalidate();
            }
            terminal.backend_mut().fail = Some(step);
            for _ in 0..2 {
                let error = show(&mut terminal, "日xy", Some((1, 0))).unwrap_err();
                assert_eq!(error.to_string(), format!("{step} failed"));
            }
            terminal.backend_mut().fail = None;
            // Going back to the old frame must not look like "no change".
            assert_eq!(
                show(&mut terminal, "ab日", Some((0, 0))).unwrap(),
                [
                    "clear",
                    "cursor None",
                    "draw 4",
                    "cursor Some((0, 0))",
                    "flush"
                ],
                "after a failed {step}"
            );
            assert_eq!(terminal.backend().screen.buffer(), &terminal.shown);
            assert!(
                show(&mut terminal, "ab日", Some((0, 0)))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn a_panic_while_drawing_keeps_the_last_frame() {
        let mut terminal = Recorder::terminal(4, 1);
        show(&mut terminal, "ab", None).unwrap();
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            terminal.draw(|frame| {
                frame.render_widget(Text::new("zzzz"), frame.area());
                panic!("while drawing");
            })
        }));
        assert!(result.is_err());
        assert!(show(&mut terminal, "ab", None).unwrap().is_empty());
        assert_eq!(terminal.backend().screen.buffer(), &terminal.shown);
    }

    #[test]
    fn a_frame_resized_by_the_callback_is_refused() {
        type Change = fn(&mut Buffer);
        let changes: [Change; 5] = [
            |buffer| buffer.resize(2, 1),
            |buffer| buffer.resize(9, 1),
            |buffer| buffer.resize(4, 5),
            |buffer| buffer.resize(0, 0),
            // Replacing the whole buffer does the same without `resize`.
            |buffer| *buffer = Buffer::empty(1, 4),
        ];
        for change in changes {
            let mut terminal = Recorder::terminal(4, 1);
            show(&mut terminal, "ab", Some((1, 0))).unwrap();

            terminal.backend_mut().calls.clear();
            let error = terminal
                .draw(|frame| change(frame.buffer_mut()))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            // Nothing was sent, so the last frame still stands.
            assert!(terminal.backend().calls.is_empty());
            assert!(show(&mut terminal, "ab", Some((1, 0))).unwrap().is_empty());

            // The same when a panic cuts the callback short.
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                terminal.draw(|frame| {
                    change(frame.buffer_mut());
                    panic!("after resizing");
                })
            }));
            assert!(result.is_err());
            assert_eq!(
                show(&mut terminal, "abc", Some((1, 0))).unwrap(),
                ["cursor None", "draw 1", "cursor Some((1, 0))", "flush"]
            );
            assert_eq!(terminal.size(), (4, 1));
            assert_eq!(terminal.backend().screen.buffer(), &terminal.shown);
        }
    }

    #[test]
    fn a_new_size_repaints_everything() {
        let mut terminal = Recorder::terminal(4, 1);
        show(&mut terminal, "abcd", Some((3, 0))).unwrap();
        for (width, height, drawn) in [(3, 1, 3), (6, 2, 4), (1, 1, 1)] {
            terminal.backend_mut().screen.resize(width, height);
            let calls = show(&mut terminal, "abcd", None).unwrap();
            assert_eq!(calls[0], "clear");
            assert!(calls.contains(&format!("draw {drawn}")), "{calls:?}");
            assert_eq!(terminal.size(), (width, height));
            assert_eq!(terminal.backend().screen.buffer(), &terminal.shown);
        }
    }

    #[test]
    fn an_empty_screen_can_be_drawn() {
        let mut terminal = Recorder::terminal(4, 1);
        show(&mut terminal, "ab", Some((0, 0))).unwrap();
        terminal.backend_mut().screen.resize(0, 0);
        show(&mut terminal, "ab", Some((0, 0))).unwrap();
        assert_eq!(terminal.backend().screen.cursor(), None);
        terminal.backend_mut().screen.resize(4, 1);
        let calls = show(&mut terminal, "ab", None).unwrap();
        assert!(calls.contains(&"draw 2".to_string()), "{calls:?}");
    }

    #[test]
    fn a_resize_event_repaints_even_at_the_same_size() {
        let mut terminal = Recorder::terminal(4, 1);
        show(&mut terminal, "abcd", None).unwrap();
        // Shrunk and grown again between frames: the terminal lost its text.
        terminal.backend_mut().screen.resize(4, 1);
        terminal.backend_mut().screen.push_event(Event::Resize {
            width: 4,
            height: 1,
        });
        terminal.read_event().unwrap();
        assert_eq!(
            show(&mut terminal, "abcd", None).unwrap(),
            ["clear", "cursor None", "draw 4", "flush"]
        );
    }

    #[test]
    fn mouse_capture_is_off_until_asked_for() {
        let mut terminal = Terminal::test(4, 1).unwrap();
        terminal.draw(|_| {}).unwrap();
        assert!(!terminal.backend().mouse_capture());
        terminal.set_mouse_capture(true).unwrap();
        assert!(terminal.backend().mouse_capture());
        terminal.set_mouse_capture(false).unwrap();
        assert!(!terminal.backend().mouse_capture());
    }

    #[test]
    fn a_session_left_by_a_panic_is_entered_again_or_left_once() {
        let _guard = session_test_guard();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut terminal = Terminal::with_backend(PanicBackend(calls.clone())).unwrap();
        terminal.set_mouse_capture(true).unwrap();
        terminal.draw(|_| {}).unwrap();
        calls.borrow_mut().clear();

        // What the hook does. The hook itself writes to the real stdout.
        LEFT_BY_PANIC.store(true, Ordering::SeqCst);
        terminal.draw(|_| {}).unwrap();
        assert_eq!(*calls.borrow(), ["enter", "mouse true", "clear"]);
        terminal.draw(|_| {}).unwrap();
        assert_eq!(calls.borrow().len(), 3);

        calls.borrow_mut().clear();
        LEFT_BY_PANIC.store(true, Ordering::SeqCst);
        drop(terminal);
        assert!(calls.borrow().is_empty(), "the hook had already left");
        assert!(!stdout_session_is_held());

        // The next session starts afresh, and leaves as usual.
        drop(Terminal::with_backend(PanicBackend(calls.clone())).unwrap());
        assert_eq!(*calls.borrow(), ["enter", "leave"]);
    }

    #[test]
    fn a_panic_caught_while_drawing_enters_again_before_any_output() {
        let _guard = session_test_guard();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut terminal = Terminal::with_backend(PanicBackend(calls.clone())).unwrap();
        terminal.set_mouse_capture(true).unwrap();
        terminal.draw(|_| {}).unwrap();
        calls.borrow_mut().clear();

        let frame = |frame: &mut Frame<'_>, panics: bool| {
            if panics {
                // What the hook does, before the callback catches the panic.
                LEFT_BY_PANIC.store(true, Ordering::SeqCst);
            }
            frame.render_widget(Text::new("ab"), frame.area());
        };
        terminal.draw(|f| frame(f, true)).unwrap();
        assert_eq!(*calls.borrow(), ["enter", "mouse true", "clear", "draw"]);

        // The session is whole again: nothing to repeat, and one leave.
        calls.borrow_mut().clear();
        terminal.draw(|f| frame(f, false)).unwrap();
        assert!(calls.borrow().is_empty());
        drop(terminal);
        assert_eq!(*calls.borrow(), ["leave"]);
    }

    struct PanicBackend(std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>);

    impl Backend for PanicBackend {
        fn size(&mut self) -> io::Result<(u16, u16)> {
            Ok((2, 1))
        }

        fn clear(&mut self) -> io::Result<()> {
            self.0.borrow_mut().push("clear");
            Ok(())
        }

        fn draw(&mut self, _runs: &[Run<'_>]) -> io::Result<()> {
            self.0.borrow_mut().push("draw");
            Ok(())
        }

        fn set_cursor(&mut self, _position: Option<(u16, u16)>) -> io::Result<()> {
            Ok(())
        }

        fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
            let call = if enabled { "mouse true" } else { "mouse false" };
            self.0.borrow_mut().push(call);
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn enter(&mut self) -> io::Result<()> {
            self.0.borrow_mut().push("enter");
            Ok(())
        }

        fn leave(&mut self) -> io::Result<()> {
            self.0.borrow_mut().push("leave");
            Ok(())
        }

        fn poll_event(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(false)
        }

        fn read_event(&mut self) -> io::Result<Event> {
            Err(io::Error::other("no event"))
        }

        fn restores_on_panic(&self) -> bool {
            true
        }
    }
}
