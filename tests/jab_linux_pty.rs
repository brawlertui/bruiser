//! End-to-end isolated PTY tests for Bruiser's Linux Jab integration.
//!
//! Spawns isolated child processes attached to real Linux PTYs (using only
//! safe Rust and `rustix::pty`) to exercise `Terminal::new()`,
//! `CrosstermBackend`, terminal restoration, idle/active PTY hang-up,
//! redirected stdin, and caught panics mid-payload.
#![cfg(target_os = "linux")]

use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::panic::{self, AssertUnwindSafe};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use bruiser::{Event, KeyCode, KeyEvent, Terminal, Text};
use rustix::fs::{Mode, OFlags, open};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize};

const CHILD_ENV: &str = "BRUISER_JAB_PTY_CHILD";
const SLAVE_PATH_ENV: &str = "BRUISER_JAB_PTY_SLAVE";

struct PtyPair {
    master: File,
    slave_path: String,
}

impl PtyPair {
    fn new() -> Self {
        let master_fd =
            openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).expect("openpt");
        grantpt(&master_fd).expect("grantpt");
        unlockpt(&master_fd).expect("unlockpt");
        // Set explicit dimensions so tests never depend on the invoking terminal.
        tcsetwinsize(
            &master_fd,
            Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("tcsetwinsize");
        let slave_path = ptsname(&master_fd, Vec::new())
            .expect("ptsname")
            .into_string()
            .expect("utf-8 ptsname");
        Self {
            master: File::from(master_fd),
            slave_path,
        }
    }

    fn open_slave_stdio(&self) -> OwnedFd {
        open(
            &self.slave_path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open slave")
    }
}

/// Detach from any invoking controlling terminal and attach the test PTY slave
/// as this child's own controlling terminal (safe Rust, works headless).
fn attach_controlling_pty() {
    let _ = rustix::process::setsid();
    if let Ok(slave_path) = env::var(SLAVE_PATH_ENV) {
        // Deliberately omit O_NOCTTY so the slave becomes our controlling TTY.
        let _ctty = open(&slave_path, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())
            .expect("attach controlling PTY");
    }
}

/// Catch `SIGHUP` inside hang-up test children so closing the PTY master
/// exercises Jab's `POLLHUP`/`UnexpectedEof` path rather than terminating the
/// child with `SIGHUP` when run from a normal terminal. Confined to the test
/// harness; production signal policy is unchanged.
fn catch_sighup_for_eof_test() -> Arc<AtomicBool> {
    let seen = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::clone(&seen))
        .expect("register SIGHUP handler in test child");
    seen
}

fn spawn_child_on_pty(test_name: &str, pty: &PtyPair) -> std::process::Child {
    let exe = env::current_exe().expect("current_exe");
    let stdin_fd = pty.open_slave_stdio();
    let stdout_fd = pty.open_slave_stdio();
    let stderr_fd = pty.open_slave_stdio();
    Command::new(exe)
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(SLAVE_PATH_ENV, &pty.slave_path)
        .stdin(Stdio::from(stdin_fd))
        .stdout(Stdio::from(stdout_fd))
        .stderr(Stdio::from(stderr_fd))
        .spawn()
        .expect("spawn child test")
}

fn wait_with_timeout(child: &mut std::process::Child, limit: Duration) -> ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child process timed out after {limit:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Drain PTY master output in a background thread so the child never blocks on
/// writing escape sequences to the PTY buffer.
fn drain_master_output(master_clone: File) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut reader = master_clone;
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        out
    })
}

#[test]
fn pty_graceful_shutdown_and_terminal_restoration() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        terminal
            .draw(|frame| {
                frame.render_widget(Text::new("ready"), frame.area());
            })
            .expect("draw");
        assert!(terminal.poll_event(Duration::from_secs(2)).expect("poll"));
        assert_eq!(
            terminal.read_event().expect("read"),
            Event::Key(KeyEvent::new(KeyCode::Char('q')))
        );
        drop(terminal);
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    // Ensure canonical + echo mode is initially enabled so we can verify restoration.
    let mut initial = tcgetattr(&probe).expect("tcgetattr initial");
    initial.local_modes |= LocalModes::ICANON | LocalModes::ECHO;
    tcsetattr(&probe, OptionalActions::Now, &initial).expect("tcsetattr initial");

    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty("pty_graceful_shutdown_and_terminal_restoration", &pty);

    // Wait briefly for child to enter raw mode and draw, then send 'q'.
    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    pty.master.write_all(b"q").expect("write q");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");

    let restored = tcgetattr(&probe).expect("tcgetattr restored");
    assert!(
        restored.local_modes.contains(LocalModes::ICANON),
        "raw mode was not restored (ICANON still off)"
    );
    assert!(
        restored.local_modes.contains(LocalModes::ECHO),
        "raw mode was not restored (ECHO still off)"
    );

    drop(probe);
    drop(pty.master);
    let raw_output = drain.join().expect("drain");
    let output = String::from_utf8_lossy(&raw_output);
    assert!(
        output.contains("ready"),
        "expected drawn frame in PTY output"
    );
}

#[test]
fn pty_idle_closure_eliminates_crossterm_infinite_loop() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let _sighup = catch_sighup_for_eof_test();
        let mut terminal = Terminal::new().expect("Terminal::new");
        let start = Instant::now();
        let err = terminal
            .poll_event(Duration::from_secs(5))
            .expect_err("closing master must return error, not loop forever");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(terminal);
        // Exit directly so libtest does not panic trying to write to the closed PTY stdout.
        std::process::exit(0);
    }

    let pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let mut child = spawn_child_on_pty("pty_idle_closure_eliminates_crossterm_infinite_loop", &pty);

    // Wait until child enters raw mode (inside poll_event), then close master.
    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(30));
    drop(pty.master);

    let start = Instant::now();
    let status = wait_with_timeout(&mut child, Duration::from_secs(3));
    assert_eq!(
        status.code(),
        Some(0),
        "child did not exit cleanly via Jab EOF handling on idle hang-up: {status}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "hang-up exit took {:?}",
        start.elapsed()
    );
    drop(probe);
}

#[test]
fn pty_active_input_closure_drains_keys_then_exits_cleanly() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let _sighup = catch_sighup_for_eof_test();
        let mut terminal = Terminal::new().expect("Terminal::new");
        assert_eq!(
            terminal.read_event().expect("read a"),
            Event::Key(KeyEvent::new(KeyCode::Char('a')))
        );
        assert_eq!(
            terminal.read_event().expect("read b"),
            Event::Key(KeyEvent::new(KeyCode::Char('b')))
        );
        let err = terminal
            .read_event()
            .expect_err("EOF after active input must return error");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        drop(terminal);
        // Exit directly so libtest does not panic trying to write to the closed PTY stdout.
        std::process::exit(0);
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let mut child = spawn_child_on_pty(
        "pty_active_input_closure_drains_keys_then_exits_cleanly",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    pty.master.write_all(b"ab").expect("write ab");
    pty.master.flush().expect("flush");
    thread::sleep(Duration::from_millis(30));
    drop(pty.master);

    let status = wait_with_timeout(&mut child, Duration::from_secs(3));
    assert_eq!(
        status.code(),
        Some(0),
        "child did not exit cleanly via Jab EOF handling after active input: {status}"
    );
    drop(probe);
}

#[test]
fn pty_caught_panic_mid_paste_keeps_discarding_state_on_resume() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Enter bracketed paste discarding state.
        assert!(
            !terminal
                .poll_event(Duration::from_millis(80))
                .expect("poll")
        );

        // Trigger a panic on the owning thread and catch it.
        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated application panic mid-paste");
        }));
        assert!(caught.is_err());

        // Resume: poll_event re-enters raw mode and reopens the descriptor
        // while preserving the parser's discarding state. Subsequent paste
        // bytes must NOT turn into typing; only the key after `\x1b[201~` arrives.
        assert!(
            terminal
                .poll_event(Duration::from_secs(2))
                .expect("poll after resume")
        );
        assert_eq!(
            terminal.read_event().expect("read after paste end"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "pty_caught_panic_mid_paste_keeps_discarding_state_on_resume",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Start an incomplete bracketed paste.
    pty.master
        .write_all(b"\x1b[200~part1")
        .expect("write start");
    pty.master.flush().expect("flush");
    // Wait until after the child catches the panic and resumes.
    thread::sleep(Duration::from_millis(200));
    // Send more hostile payload followed by the paste terminator and 'k'.
    pty.master
        .write_all(b"rm -rf /\r\x03\x1b[201~k")
        .expect("write rest");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn pty_performance_latency_and_throughput() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // 1. Measure 10,000 ASCII key events through the real PTY + Jab reader.
        let mut count = 0usize;
        let t0 = Instant::now();
        while count < 10_000 {
            let ev = terminal.read_event().expect("read");
            assert_eq!(ev, Event::Key(KeyEvent::new(KeyCode::Char('a'))));
            count += 1;
        }
        let elapsed = t0.elapsed();
        let rate = count as f64 / elapsed.as_secs_f64();
        eprintln!(
            "JAB_PERF_KEYS: count={count} elapsed_ms={:.2} keys_per_sec={:.0}",
            elapsed.as_secs_f64() * 1000.0,
            rate
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty("pty_performance_latency_and_throughput", &pty);

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let payload = [b'a'; 1000];
    for _ in 0..10 {
        pty.master.write_all(&payload).expect("write chunk");
        pty.master.flush().expect("flush");
    }

    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    assert!(status.success(), "perf child failed: {status}");
    drop(probe);
    drop(pty.master);
    let output = String::from_utf8_lossy(&drain.join().expect("drain")).into_owned();
    let perf_line = output
        .lines()
        .find(|line| line.contains("JAB_PERF_KEYS"))
        .expect("missing perf output");
    println!("{perf_line}");
}

#[test]
fn regression_b1_caught_panic_with_terminator_already_in_kernel_does_not_stick() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Enter bracketed paste discarding state.
        assert!(
            !terminal
                .poll_event(Duration::from_millis(80))
                .expect("poll")
        );

        // Wait briefly so parent can queue `\x1b[201~k` into the kernel BEFORE panic.
        thread::sleep(Duration::from_millis(80));

        // Panic on the owning thread and catch it.
        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated panic with terminator already in kernel");
        }));
        assert!(caught.is_err());

        // Resume: the terminator was already in the kernel, so the parser must
        // NOT be stuck discarding; `'k'` must arrive cleanly.
        assert!(
            terminal
                .poll_event(Duration::from_millis(500))
                .expect("poll after resume"),
            "parser permanently stuck after panic hook flushed terminator"
        );
        assert_eq!(
            terminal.read_event().expect("read k"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_b1_caught_panic_with_terminator_already_in_kernel_does_not_stick",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    pty.master
        .write_all(b"\x1b[200~part1")
        .expect("write start");
    pty.master.flush().expect("flush");
    // Wait until child has read `\x1b[200~part1` and entered the 80ms pre-panic sleep.
    thread::sleep(Duration::from_millis(100));
    // Queue terminator + 'k' in kernel BEFORE child panics.
    pty.master
        .write_all(b"\x1b[201~k")
        .expect("write terminator");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_s3_unread_input_preserved_across_successive_sessions() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        {
            let mut t1 = Terminal::new().expect("Terminal::new 1");
            assert_eq!(
                t1.read_event().expect("read a"),
                Event::Key(KeyEvent::new(KeyCode::Char('a')))
            );
            // Drop t1 while 'b' was already read into userspace buffer.
        }
        {
            let mut t2 = Terminal::new().expect("Terminal::new 2");
            assert!(
                t2.poll_event(Duration::from_millis(300))
                    .expect("poll in session 2"),
                "unread 'b' from session 1 was lost"
            );
            assert_eq!(
                t2.read_event().expect("read b"),
                Event::Key(KeyEvent::new(KeyCode::Char('b')))
            );
        }
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_s3_unread_input_preserved_across_successive_sessions",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    pty.master.write_all(b"ab").expect("write ab");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_closure_after_caught_panic_normalises_to_unexpected_eof() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let _sighup = catch_sighup_for_eof_test();
        let mut terminal = Terminal::new().expect("Terminal::new");
        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated panic before hang-up");
        }));
        assert!(caught.is_err());

        // Wait for parent to close the PTY master.
        thread::sleep(Duration::from_millis(150));

        let err = terminal
            .poll_event(Duration::from_millis(500))
            .expect_err("hang-up after caught panic must fail");
        assert_eq!(
            err.kind(),
            io::ErrorKind::UnexpectedEof,
            "expected UnexpectedEof, got {err:?}"
        );
        drop(terminal);
        std::process::exit(0);
    }

    let pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let mut child = spawn_child_on_pty(
        "regression_closure_after_caught_panic_normalises_to_unexpected_eof",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(60));
    drop(pty.master);

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert_eq!(
        status.code(),
        Some(0),
        "child did not exit cleanly via Jab EOF handling after caught panic: {status}"
    );
    drop(probe);
}

#[test]
fn regression_b1_uncaught_panic_drains_late_streaming_payload_and_preserves_trailing_key() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Enter bracketed paste discarding state.
        assert!(
            !terminal
                .poll_event(Duration::from_millis(80))
                .expect("poll")
        );
        // Uncaught panic mid-paste!
        panic!("simulated uncaught panic mid-paste");
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let mut initial = tcgetattr(&probe).expect("tcgetattr initial");
    initial.local_modes |= LocalModes::ICANON | LocalModes::ECHO;
    tcsetattr(&probe, OptionalActions::Now, &initial).expect("tcsetattr initial");

    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_b1_uncaught_panic_drains_late_streaming_payload_and_preserves_trailing_key",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Start the paste.
    pty.master
        .write_all(b"\x1b[200~part1")
        .expect("write start");
    pty.master.flush().expect("flush");
    // Wait until the child finishes poll_event(80ms) and enters the panic hook.
    thread::sleep(Duration::from_millis(110));
    // Stream late hostile payload + terminator + trailing 'Z' within the 200ms drain window.
    pty.master
        .write_all(b"rm -rf /\r\x1b[201~Z\n")
        .expect("write late payload");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(!status.success(), "uncaught panic child should fail");

    let restored = tcgetattr(&probe).expect("tcgetattr restored");
    assert!(
        restored.local_modes.contains(LocalModes::ICANON),
        "raw mode was not restored after uncaught panic"
    );

    // Put probe in non-blocking mode and verify ONLY the trailing 'Z\n' remains,
    // not the late paste payload `rm -rf /\r`.
    let nonblock_slave = open(
        &pty.slave_path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    )
    .expect("open nonblock slave");
    let mut leftover = [0u8; 64];
    let n = rustix::io::read(&nonblock_slave, &mut leftover).expect("read leftover");
    assert_eq!(
        &leftover[..n],
        b"Z\n",
        "late paste payload leaked or trailing key was lost"
    );

    drop(nonblock_slave);
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_b1_caught_panic_with_terminator_buffered_locally_in_unread_buf() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Fill MAX_EVENTS (256) so the paste + terminator + 'k' sit in unread_buf.
        assert!(terminal.poll_event(Duration::from_secs(2)).expect("poll"));

        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated panic with terminator in local unread_buf");
        }));
        assert!(caught.is_err());

        for i in 0..256 {
            assert_eq!(
                terminal.read_event().expect("read queued a"),
                Event::Key(KeyEvent::new(KeyCode::Char('a'))),
                "mismatch at {i}"
            );
        }
        assert!(
            terminal
                .poll_event(Duration::from_millis(500))
                .expect("poll after draining 256"),
            "trailing 'k' after locally-buffered paste was lost"
        );
        assert_eq!(
            terminal.read_event().expect("read k"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_b1_caught_panic_with_terminator_buffered_locally_in_unread_buf",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let mut burst = vec![b'a'; 256];
    burst.extend_from_slice(b"\x1b[200~secret\x1b[201~k");
    pty.master.write_all(&burst).expect("write burst");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_b1_caught_panic_with_incomplete_paste_in_unread_buf_and_terminator_in_kernel() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Fill MAX_EVENTS (256) so `'b'` + incomplete paste `\x1b[200~part1`
        // sit buffered inside Jab's unread_buf while the terminator remains in
        // the kernel.
        assert!(terminal.poll_event(Duration::from_secs(2)).expect("poll"));

        // Wait briefly so parent queues `\x1b[201~k` in the kernel BEFORE panic.
        thread::sleep(Duration::from_millis(100));

        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated panic with incomplete paste in unread_buf and terminator in kernel");
        }));
        assert!(caught.is_err());

        for i in 0..256 {
            assert_eq!(
                terminal.read_event().expect("read queued a"),
                Event::Key(KeyEvent::new(KeyCode::Char('a'))),
                "mismatch at {i}"
            );
        }
        assert_eq!(
            terminal.read_event().expect("read buffered b"),
            Event::Key(KeyEvent::new(KeyCode::Char('b')))
        );
        assert!(
            terminal
                .poll_event(Duration::from_millis(500))
                .expect("poll after draining buffered events"),
            "parser stuck after panic hook drained kernel terminator for buffered incomplete paste"
        );
        assert_eq!(
            terminal.read_event().expect("read k"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_b1_caught_panic_with_incomplete_paste_in_unread_buf_and_terminator_in_kernel",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Burst 1: 256 'a's fill MAX_EVENTS, leaving 'b' + incomplete paste in unread_buf.
    let mut burst = vec![b'a'; 256];
    burst.extend_from_slice(b"b\x1b[200~part1");
    pty.master.write_all(&burst).expect("write burst 1");
    pty.master.flush().expect("flush burst 1");

    // Queue the paste terminator + trailing 'k' in the kernel while the child
    // is in its pre-panic sleep.
    thread::sleep(Duration::from_millis(40));
    pty.master
        .write_all(b"\x1b[201~k")
        .expect("write terminator in kernel");
    pty.master.flush().expect("flush terminator");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_b1_caught_panic_with_split_terminator_across_panic_boundary() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Enter paste and consume partial terminator `\x1b[20`.
        assert!(
            !terminal
                .poll_event(Duration::from_millis(80))
                .expect("poll")
        );

        // Wait briefly for parent to write `1~k` into the kernel before panic.
        thread::sleep(Duration::from_millis(80));

        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated panic mid-terminator");
        }));
        assert!(caught.is_err());

        assert!(
            terminal
                .poll_event(Duration::from_millis(500))
                .expect("poll after resume"),
            "parser stuck after split terminator across panic boundary"
        );
        assert_eq!(
            terminal.read_event().expect("read k"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_b1_caught_panic_with_split_terminator_across_panic_boundary",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    pty.master
        .write_all(b"\x1b[200~part1\x1b[20")
        .expect("write partial terminator");
    pty.master.flush().expect("flush");
    thread::sleep(Duration::from_millis(100));
    pty.master
        .write_all(b"1~k")
        .expect("write rest of terminator");
    pty.master.flush().expect("flush");

    let status = wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(status.success(), "child failed: {status}");
    drop(probe);
    drop(pty.master);
    let _ = drain.join();
}

#[test]
fn regression_slice3_large_paste_caught_panic_exceeding_drain_limit_recovers_cleanly() {
    if env::var_os(CHILD_ENV).is_some() {
        attach_controlling_pty();
        let mut terminal = Terminal::new().expect("Terminal::new");
        // Enter bracketed paste discarding state.
        assert!(
            !terminal
                .poll_event(Duration::from_millis(80))
                .expect("poll")
        );

        // Panic on the owning thread and catch it while a large hostile paste
        // is streaming continuously past SHUTDOWN_DRAIN_LIMIT (200 ms).
        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("simulated caught panic during large streaming paste");
        }));
        assert!(caught.is_err());

        // Resume: the panic hook hit its 200 ms drain limit and swept without
        // blind TCIFLUSH. None of the hostile paste bytes may ever become key
        // events, and once the late terminator arrives, 'k' must be delivered
        // cleanly (no permanent keyboard lockup).
        assert!(
            terminal
                .poll_event(Duration::from_secs(5))
                .expect("poll after large-paste caught panic"),
            "keyboard permanently locked up after large-paste caught panic"
        );
        assert_eq!(
            terminal.read_event().expect("read k"),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        return;
    }

    let mut pty = PtyPair::new();
    let probe = pty.open_slave_stdio();
    let drain = drain_master_output(pty.master.try_clone().expect("clone master"));
    let mut child = spawn_child_on_pty(
        "regression_slice3_large_paste_caught_panic_exceeding_drain_limit_recovers_cleanly",
        &pty,
    );

    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < enter_deadline {
        let current = tcgetattr(&probe).expect("tcgetattr");
        if !current.local_modes.contains(LocalModes::ICANON) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Start the bracketed paste.
    pty.master
        .write_all(b"\x1b[200~")
        .expect("write paste start");
    pty.master.flush().expect("flush start");
    // Wait until the child enters the panic hook (~80 ms poll).
    thread::sleep(Duration::from_millis(90));

    // Stream ~320 KB of hostile shell commands continuously across ~360 ms
    // (well past the 200 ms SHUTDOWN_DRAIN_LIMIT), ending with `\x1b[201~k`.
    // Omit 0x03/0x1c because the panic hook briefly restores cooked mode
    // (ISIG) between `leave_for_panic` and post-catch re-entry.
    let chunk = b"rm -rf /\r:q!\nsudo reboot\n".repeat(128);
    let mut master = pty.master;
    let streamer = thread::spawn(move || {
        for _ in 0..120 {
            master.write_all(&chunk).expect("write large paste chunk");
            master.flush().expect("flush chunk");
            thread::sleep(Duration::from_millis(3));
        }
        master
            .write_all(b"\x1b[201~k")
            .expect("write paste end + k");
        master.flush().expect("flush end");
        master
    });

    let status = wait_with_timeout(&mut child, Duration::from_secs(8));
    assert!(status.success(), "child failed: {status}");
    let master = streamer.join().expect("join streamer");
    drop(probe);
    drop(master);
    let _ = drain.join();
}
