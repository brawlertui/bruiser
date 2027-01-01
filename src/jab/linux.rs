//! Linux non-blocking terminal input reader for Jab (Slice 2).
//!
//! Opens an independent non-blocking descriptor for the terminal input device
//! (`O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY`) without mutating `stdin`
//! or `stdout` file status flags, polls it alongside a `SIGWINCH` self-pipe,
//! feeds bytes through [`crate::jab::parser::Parser`] with bounded per-turn
//! budgets, and handles hang-ups, backpressure, recoverable warnings, and
//! conditional shutdown draining.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FileType, Mode, OFlags, Stat, fstat, major, minor, open};
use rustix::io::Errno;
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::getsid;
use rustix::stdio::stdin;
use rustix::termios::{QueueSelector, isatty, tcflush, tcgetsid, tcgetwinsize};
use signal_hook::SigId;
use signal_hook::consts::SIGWINCH;
use signal_hook::low_level::pipe as signal_pipe;

use crate::event::Event;
use crate::jab::parser::{DiscardState, InputError, Parser};

/// Stack/buffer size for each non-blocking `read()` from the terminal.
const READ_BUF_SIZE: usize = 4096;

/// Maximum bytes read from the terminal in a single poll/read turn, preventing
/// continuous input floods from starving rendering or timers.
const MAX_READ_BYTES_PER_TURN: usize = 16 * 1024;

/// Maximum `read()` syscalls in a single turn (including `EINTR` retries).
const MAX_READ_ITERS_PER_TURN: usize = 16;

/// Maximum iterations when draining the `SIGWINCH` self-pipe in one turn.
const MAX_SIGNAL_DRAIN_ITERS: usize = 64;

/// Fixed total time limit for draining an incomplete paste/string in `leave()`
/// before falling back to `tcflush(TCIFLUSH)`.
pub(crate) const SHUTDOWN_DRAIN_LIMIT: Duration = Duration::from_millis(200);

/// Maximum 1-byte reads during shutdown draining before re-checking the clock.
const SHUTDOWN_CLOCK_CHECK_STRIDE: usize = 64;

/// Maximum immediately-buffered bytes swept 1 byte at a time by the panic hook
/// after [`SHUTDOWN_DRAIN_LIMIT`] elapses. Caps the final non-blocking sweep to
/// one [`READ_BUF_SIZE`] chunk without blindly flushing an unseen payload
/// terminator via `TCIFLUSH`; any bytes still queued in the kernel beyond this
/// limit are left intact and read safely if a caught-panic session resumes.
const PANIC_FINAL_SWEEP_BYTES: usize = READ_BUF_SIZE;

/// Extra tail headroom in [`LinuxReader::unread_buf`] so rewriting an
/// incomplete payload tail to reflect partial-terminator progress made by the
/// panic hook always fits without allocation.
const UNREAD_BUF_CAP: usize = READ_BUF_SIZE + 16;

/// Sentinel stored in [`STDOUT_DISCARD_STATE`] when the panic hook cleanly
/// drained an incomplete payload up to its terminator without flushing.
const PANIC_DRAINED_CLEANLY: u8 = 14;

/// Lock-free discarding state snapshot read and updated by the panic hook.
///
/// Encodes [`DiscardState`] (`0..=13`) or [`PANIC_DRAINED_CLEANLY`] (`14`).
static STDOUT_DISCARD_STATE: AtomicU8 = AtomicU8::new(0);

/// Owner ID of the single active `LinuxReader` allowed to publish to
/// [`STDOUT_DISCARD_STATE`] (`0` = unclaimed). Prevents concurrent
/// `CrosstermBackend::stdout()` instances from clobbering the live session's
/// panic state.
static STDOUT_DISCARD_OWNER: AtomicU64 = AtomicU64::new(0);
static NEXT_OWNER_ID: AtomicU64 = AtomicU64::new(1);

/// Incremented each time the panic hook runs so in-process session carryover
/// never replays stale input from before a panic.
static PANIC_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Bounded unread input saved on clean `leave()` of the stdout session and
/// restored by a successive stdout session attached to the exact same terminal
/// device within the same process. Never locked by the panic hook.
struct Carryover {
    dev: u64,
    rdev: u64,
    ino: u64,
    panic_gen: u64,
    events: VecDeque<Event>,
    unread: [u8; READ_BUF_SIZE],
    unread_len: usize,
}

static STDOUT_CARRYOVER: Mutex<Option<Carryover>> = Mutex::new(None);

/// Flags used on every terminal `open()` call: read-only, non-blocking,
/// close-on-exec, and never acquiring a controlling terminal.
const OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOCTTY);

/// Returns `true` if the active stdout session is currently discarding an
/// incomplete payload (bracketed paste, OSC/DCS/APC string, or oversized CSI).
#[cfg(test)]
pub(crate) fn stdout_session_is_discarding() -> bool {
    DiscardState::from_u8(STDOUT_DISCARD_STATE.load(Ordering::Acquire)).is_discarding()
}

/// Bounded, allocation-free, lock-free input drain called by the panic hook
/// while the terminal is still in raw mode.
///
/// - If the active stdout session is not discarding, does nothing (leaving
///   type-ahead intact).
/// - If it is discarding, reads 1 byte at a time until either the payload
///   terminator arrives (stopping right at the terminator without flushing and
///   recording [`PANIC_DRAINED_CLEANLY`] so a caught panic resumes cleanly) or
///   [`SHUTDOWN_DRAIN_LIMIT`] elapses.
/// - At [`SHUTDOWN_DRAIN_LIMIT`], performs a bounded non-blocking 1-byte sweep
///   of already-buffered kernel input (up to [`PANIC_FINAL_SWEEP_BYTES`])
///   instead of calling `tcflush(TCIFLUSH)`, so every removed byte advances
///   [`DiscardState`] and a terminator already in the kernel queue is never
///   blindly destroyed.
pub(crate) fn drain_stdout_input_on_panic() {
    PANIC_GENERATION.fetch_add(1, Ordering::AcqRel);
    let initial = DiscardState::from_u8(STDOUT_DISCARD_STATE.load(Ordering::Acquire));
    if !initial.is_discarding() {
        return;
    }
    let Ok(fd) = open_terminal_input() else {
        return;
    };
    let (final_state, finished_cleanly) =
        drain_fd_discard_state(&fd, initial, SHUTDOWN_DRAIN_LIMIT);
    if finished_cleanly {
        STDOUT_DISCARD_STATE.store(PANIC_DRAINED_CLEANLY, Ordering::Release);
    } else {
        STDOUT_DISCARD_STATE.store(final_state.to_u8(), Ordering::Release);
    }
}

/// Bounded, non-blocking 1-byte sweep of already-queued kernel bytes without
/// discarding any byte unseen. Returns `(final_state, finished_cleanly)`.
fn sweep_fd_discard_state_nonblocking(
    fd: &OwnedFd,
    mut state: DiscardState,
    max_bytes: usize,
) -> (DiscardState, bool) {
    let mut one = [0u8; 1];
    let mut consumed = 0usize;
    let mut intr_retries = 0usize;

    while state.is_discarding() && consumed < max_bytes {
        match rustix::io::read(fd, &mut one) {
            Ok(1) => {
                consumed += 1;
                state = state.step_byte(one[0]);
            }
            Ok(0) | Ok(_) | Err(Errno::AGAIN) => break,
            Err(Errno::INTR) => {
                intr_retries += 1;
                if intr_retries >= SHUTDOWN_CLOCK_CHECK_STRIDE {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    if !state.is_discarding() {
        (DiscardState::None, true)
    } else {
        (state, false)
    }
}

/// Allocation-free, lock-free bounded 1-byte drain of `fd` starting from a
/// discarding [`DiscardState`]. Returns `(final_state, finished_cleanly)`.
///
/// Never calls `tcflush(TCIFLUSH)`: when `limit` elapses, sweeps up to
/// [`PANIC_FINAL_SWEEP_BYTES`] immediately-available bytes through
/// [`DiscardState::step_byte`] so a resumed caught panic never loses an
/// already-queued terminator or desynchronises a split terminator.
fn drain_fd_discard_state(
    fd: &OwnedFd,
    mut state: DiscardState,
    limit: Duration,
) -> (DiscardState, bool) {
    let deadline = Instant::now() + limit;
    let mut one = [0u8; 1];

    while state.is_discarding() {
        let now = Instant::now();
        if now >= deadline {
            return sweep_fd_discard_state_nonblocking(fd, state, PANIC_FINAL_SWEEP_BYTES);
        }

        let wait = duration_to_timespec(deadline.saturating_duration_since(now));
        let mut fds = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Err(Errno::INTR) => continue,
            Err(_) => return (state, false),
            Ok(0) => {
                if Instant::now() >= deadline {
                    return sweep_fd_discard_state_nonblocking(fd, state, PANIC_FINAL_SWEEP_BYTES);
                }
                continue;
            }
            Ok(_) => {
                let revents = fds[0].revents();
                if !revents.contains(PollFlags::IN) {
                    if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
                        return (state, false);
                    }
                    continue;
                }

                let mut steps = 0usize;
                while state.is_discarding() {
                    if steps >= SHUTDOWN_CLOCK_CHECK_STRIDE {
                        if Instant::now() >= deadline {
                            return sweep_fd_discard_state_nonblocking(
                                fd,
                                state,
                                PANIC_FINAL_SWEEP_BYTES,
                            );
                        }
                        steps = 0;
                    }
                    match rustix::io::read(fd, &mut one) {
                        Ok(1) => {
                            steps += 1;
                            state = state.step_byte(one[0]);
                        }
                        Ok(0) => {
                            if is_fd_hung_up(fd) {
                                return (state, false);
                            }
                            break;
                        }
                        Ok(_) => break,
                        Err(Errno::AGAIN) => break,
                        Err(Errno::INTR) => {
                            steps += 1;
                            continue;
                        }
                        Err(_) => return (state, false),
                    }
                }
            }
        }
    }

    (DiscardState::None, true)
}

/// Linux non-blocking terminal input reader backed by Jab's incremental parser.
pub(crate) struct LinuxReader {
    tty_fd: OwnedFd,
    sig_read: OwnedFd,
    sig_id: SigId,
    parser: Parser,
    /// Unconsumed tail from the most recent `read()` when `Parser::feed`
    /// applied backpressure. Kept in O(1) bounded memory.
    unread_buf: [u8; UNREAD_BUF_CAP],
    unread_start: usize,
    unread_end: usize,
    /// Coalesced resize event waiting to be delivered.
    pending_resize: Option<Event>,
    /// True once the terminal descriptor has reported hang-up / EOF / `EIO`.
    closed: bool,
    /// Most recent recoverable stall warning from the parser while the current
    /// payload is still being discarded. Cleared once the payload ends.
    last_warning: Option<InputError>,
    /// Timestamp when the current uninterrupted discarding span began.
    discard_started_at: Option<Instant>,
    /// Parser discard generation last observed by [`Self::sync_discarding_state`].
    last_discard_generation: u64,
    /// Unique owner ID if this reader owns [`STDOUT_DISCARD_STATE`] and
    /// in-process stdout carryover.
    owner_id: Option<u64>,
}

impl LinuxReader {
    /// Open a fresh terminal input reader for the current process.
    pub(crate) fn open(tracks_stdout_session: bool) -> io::Result<Self> {
        let tty_fd = open_terminal_input()?;
        Self::from_owned_fd(tty_fd, tracks_stdout_session)
    }

    /// Construct a reader from an already-opened non-blocking terminal fd.
    /// Useful for isolated PTY testing.
    pub(crate) fn from_owned_fd(tty_fd: OwnedFd, tracks_stdout_session: bool) -> io::Result<Self> {
        let (sig_read, sig_id) = register_sigwinch_pipe()?;
        let owner_id = if tracks_stdout_session {
            let candidate = NEXT_OWNER_ID.fetch_add(1, Ordering::Relaxed);
            if STDOUT_DISCARD_OWNER
                .compare_exchange(0, candidate, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                STDOUT_DISCARD_STATE.store(0, Ordering::Release);
                Some(candidate)
            } else {
                None
            }
        } else {
            None
        };

        let mut reader = Self {
            tty_fd,
            sig_read,
            sig_id,
            parser: Parser::new(),
            unread_buf: [0u8; UNREAD_BUF_CAP],
            unread_start: 0,
            unread_end: 0,
            pending_resize: None,
            closed: false,
            last_warning: None,
            discard_started_at: None,
            last_discard_generation: 0,
            owner_id,
        };

        if reader.owner_id.is_some() {
            reader.restore_carryover_if_matching();
            reader.sync_discarding_state(Instant::now());
        }

        Ok(reader)
    }

    fn restore_carryover_if_matching(&mut self) {
        let saved = {
            let mut guard = STDOUT_CARRYOVER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        let Some(carry) = saved else {
            return;
        };
        if carry.panic_gen != PANIC_GENERATION.load(Ordering::Acquire) {
            return;
        }
        let Ok(st) = fstat(&self.tty_fd) else {
            return;
        };
        if st.st_dev == carry.dev && st.st_rdev == carry.rdev && st.st_ino == carry.ino {
            self.parser.restore_queued_events(carry.events);
            let len = carry.unread_len.min(READ_BUF_SIZE);
            self.unread_buf[..len].copy_from_slice(&carry.unread[..len]);
            self.unread_start = 0;
            self.unread_end = len;
        }
    }

    fn save_carryover(&mut self) {
        if self.owner_id.is_none() {
            return;
        }
        let mut guard = STDOUT_CARRYOVER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.closed || self.parser.is_discarding() {
            *guard = None;
            return;
        }
        let has_unread = self.unread_start < self.unread_end;
        if !self.parser.has_events() && !has_unread {
            *guard = None;
            return;
        }
        let Ok(st) = fstat(&self.tty_fd) else {
            *guard = None;
            return;
        };
        let mut unread = [0u8; READ_BUF_SIZE];
        let unread_len = (self.unread_end - self.unread_start).min(READ_BUF_SIZE);
        unread[..unread_len]
            .copy_from_slice(&self.unread_buf[self.unread_start..self.unread_start + unread_len]);
        self.unread_start = 0;
        self.unread_end = 0;
        *guard = Some(Carryover {
            dev: st.st_dev,
            rdev: st.st_rdev,
            ino: st.st_ino,
            panic_gen: PANIC_GENERATION.load(Ordering::Acquire),
            events: self.parser.take_queued_events(),
            unread,
            unread_len,
        });
    }

    /// Reopen the terminal descriptor and refresh the `SIGWINCH` registration
    /// while preserving the existing [`Parser`] state and resize notifications
    /// across a caught panic.
    pub(crate) fn reopen_preserving_parser(&mut self) -> io::Result<()> {
        let new_tty = match open_terminal_input() {
            Ok(fd) => fd,
            Err(err) if is_closure_io_error(&err) => {
                self.closed = true;
                return Err(closed_error());
            }
            Err(err) => return Err(err),
        };
        self.reopen_preserving_parser_with_fd(new_tty)
    }

    /// Testable core of [`Self::reopen_preserving_parser`] accepting an
    /// already-opened replacement terminal descriptor.
    pub(crate) fn reopen_preserving_parser_with_fd(&mut self, new_tty: OwnedFd) -> io::Result<()> {
        let (new_sig_read, new_sig_id) = register_sigwinch_pipe()?;
        let old_sig_id = std::mem::replace(&mut self.sig_id, new_sig_id);
        signal_hook::low_level::unregister(old_sig_id);

        // Drain the previous SIGWINCH pipe before dropping it so a resize
        // delivered during unwinding or before resume is never lost.
        let had_pending_sigwinch = drain_signal_pipe(&self.sig_read);
        self.tty_fd = new_tty;
        self.sig_read = new_sig_read;
        self.closed = false;

        if had_pending_sigwinch || self.pending_resize.is_some() {
            if let Ok(ws) = tcgetwinsize(&self.tty_fd) {
                self.pending_resize = Some(Event::Resize {
                    width: ws.ws_col,
                    height: ws.ws_row,
                });
            }
        }

        let now = Instant::now();
        if self.owner_id.is_some() {
            let raw = STDOUT_DISCARD_STATE.load(Ordering::Acquire);
            if raw == PANIC_DRAINED_CLEANLY {
                if self.parser.is_discarding() {
                    self.parser
                        .sync_discard_state_from_panic(DiscardState::None, now);
                } else if self.unread_start < self.unread_end {
                    let (state, start) = self.parser.probe_unread_discard_state(
                        &self.unread_buf[self.unread_start..self.unread_end],
                    );
                    if state.is_discarding() {
                        if let Some(offset) = start {
                            self.unread_end = self.unread_start + offset;
                            if self.unread_start == self.unread_end {
                                self.unread_start = 0;
                                self.unread_end = 0;
                            }
                            if offset == 0 {
                                self.parser.clear_incomplete_introducer();
                            }
                        }
                    }
                }
                self.last_warning = None;
                self.discard_started_at = None;
            } else {
                let state = DiscardState::from_u8(raw);
                if state.is_discarding() {
                    if self.parser.is_discarding() {
                        self.parser.sync_discard_state_from_panic(state, now);
                    } else if self.unread_start < self.unread_end {
                        self.sync_unread_discard_state_from_panic(state);
                    }
                }
            }
        }

        self.sync_discarding_state(now);
        Ok(())
    }

    /// Rewrite an incomplete discarding payload tail in `unread_buf` so that
    /// when backpressure clears, the parser enters the exact [`DiscardState`]
    /// (including partial terminator progress) reached by the panic hook.
    fn sync_unread_discard_state_from_panic(&mut self, state: DiscardState) {
        let (unread_state, start) = self
            .parser
            .probe_unread_discard_state(&self.unread_buf[self.unread_start..self.unread_end]);
        if !unread_state.is_discarding() {
            return;
        }
        let Some(offset) = start else {
            return;
        };
        let mut canonical = [0u8; 11];
        let canonical_len = match state {
            DiscardState::BracketedPaste { end_matched } => {
                canonical[..6].copy_from_slice(b"\x1b[200~");
                let matched = usize::from(end_matched.min(5));
                canonical[6..6 + matched].copy_from_slice(&b"\x1b[201~"[..matched]);
                6 + matched
            }
            DiscardState::DiscardString { kind, esc_seen } => {
                let prefix: &[u8; 3] = match kind {
                    crate::jab::parser::StringKind::Osc => b"\x1b]0",
                    crate::jab::parser::StringKind::Dcs => b"\x1bP0",
                    crate::jab::parser::StringKind::Apc => b"\x1b_G",
                };
                canonical[..3].copy_from_slice(prefix);
                if esc_seen {
                    canonical[3] = 0x1b;
                    4
                } else {
                    3
                }
            }
            // DiscardCsi has no partial-terminator state to preserve.
            DiscardState::DiscardCsi | DiscardState::None => return,
        };

        if self.unread_start > 0 {
            self.unread_buf
                .copy_within(self.unread_start..self.unread_start + offset, 0);
            self.unread_start = 0;
        }
        if offset == 0 {
            self.parser.clear_incomplete_introducer();
        }
        if offset + canonical_len <= UNREAD_BUF_CAP {
            self.unread_buf[offset..offset + canonical_len]
                .copy_from_slice(&canonical[..canonical_len]);
            self.unread_end = offset + canonical_len;
        }
    }

    /// Mark the reader as closed (used when post-panic terminal re-entry
    /// observes hang-up before the reader itself runs).
    pub(crate) fn mark_closed(&mut self) {
        self.closed = true;
    }

    /// Drain any incomplete payload while still in raw mode, preserve safe
    /// unread input for a successive in-process stdout session, and drop the
    /// reader.
    pub(crate) fn finish_session(mut self, limit: Duration) {
        self.drain_incomplete_payload(limit);
        self.save_carryover();
    }

    /// Wait up to `timeout` for an event to become available.
    ///
    /// Returns `Ok(true)` if an event is ready for [`Self::read_event`],
    /// `Ok(false)` if `timeout` elapsed with no event, or `Err` on a real I/O
    /// failure (such as terminal hang-up). Recoverable parser stall warnings
    /// are never returned as `io::Error`.
    pub(crate) fn poll_event(&mut self, timeout: Duration) -> io::Result<bool> {
        if self.has_ready_event() {
            return Ok(true);
        }
        if self.closed {
            return Err(closed_error());
        }

        let start = Instant::now();
        let outer_deadline = start.checked_add(timeout);
        let mut did_zero_poll = false;

        loop {
            let now = Instant::now();
            self.feed_unread_buffer(now);
            if self.has_ready_event() {
                return Ok(true);
            }

            let remaining = match outer_deadline {
                Some(deadline) => deadline.saturating_duration_since(now),
                None => Duration::MAX,
            };

            if remaining.is_zero() && did_zero_poll {
                return Ok(false);
            }

            let poll_wait = match self.parser.next_deadline() {
                Some(parser_deadline) => {
                    remaining.min(parser_deadline.saturating_duration_since(now))
                }
                None => remaining,
            };
            if poll_wait.is_zero() {
                did_zero_poll = true;
            }

            match self.poll_once(Some(poll_wait))? {
                PollOutcome::Timeout => {
                    let after = Instant::now();
                    if self.can_flush_expired() {
                        self.flush_expired_and_sync(after);
                    }
                    if self.has_ready_event() {
                        return Ok(true);
                    }
                    if outer_deadline.is_some_and(|d| after >= d) {
                        return Ok(false);
                    }
                }
                PollOutcome::Activity => {
                    if self.has_ready_event() {
                        return Ok(true);
                    }
                    if self.closed {
                        return Err(closed_error());
                    }
                    if outer_deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(false);
                    }
                }
                PollOutcome::Interrupted => {
                    if outer_deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(false);
                    }
                }
            }
        }
    }

    /// Block until the next event is available or the terminal closes.
    pub(crate) fn read_event(&mut self) -> io::Result<Event> {
        if let Some(event) = self.pop_ready_event() {
            return Ok(event);
        }
        if self.closed {
            return Err(closed_error());
        }

        loop {
            let now = Instant::now();
            self.feed_unread_buffer(now);
            if let Some(event) = self.pop_ready_event() {
                return Ok(event);
            }

            let poll_wait = self
                .parser
                .next_deadline()
                .map(|deadline| deadline.saturating_duration_since(now));

            match self.poll_once(poll_wait)? {
                PollOutcome::Timeout => {
                    let after = Instant::now();
                    if self.can_flush_expired() {
                        self.flush_expired_and_sync(after);
                    }
                }
                PollOutcome::Activity | PollOutcome::Interrupted => {}
            }

            if let Some(event) = self.pop_ready_event() {
                return Ok(event);
            }
            if self.closed {
                return Err(closed_error());
            }
        }
    }

    /// Bounded, conditional shutdown draining called from `leave()` while the
    /// terminal is still in raw mode.
    ///
    /// - If neither the parser nor `unread_buf` has an incomplete payload, does
    ///   nothing (neither reads nor flushes, preserving type-ahead for the
    ///   shell and unread input for in-process session carryover).
    /// - If a payload is incomplete (already in the parser or queued in
    ///   `unread_buf` under backpressure), drains 1 byte at a time until either
    ///   the terminator arrives (stopping without flushing and without reading
    ///   past it) or `limit` elapses (flushing unread input with `TCIFLUSH`).
    pub(crate) fn drain_incomplete_payload(&mut self, limit: Duration) {
        let (effective_state, _) = self
            .parser
            .probe_unread_discard_state(&self.unread_buf[self.unread_start..self.unread_end]);
        if !effective_state.is_discarding() {
            return;
        }

        // Advance any buffered unread bytes through the parser so it enters
        // the exact discarding state before draining from the kernel.
        let now = Instant::now();
        while self.unread_start < self.unread_end {
            while self.parser.pop().is_some() {}
            let b = self.unread_buf[self.unread_start];
            let used = self.parser.feed(&[b], now);
            if used == 0 {
                break;
            }
            self.unread_start += 1;
        }
        if self.unread_start == self.unread_end {
            self.unread_start = 0;
            self.unread_end = 0;
        }
        while self.parser.pop().is_some() {}
        if !self.parser.is_discarding() {
            self.sync_discarding_state(Instant::now());
            return;
        }
        if self.closed {
            return;
        }

        let deadline = Instant::now() + limit;
        let mut one = [0u8; 1];

        while self.parser.is_discarding() {
            let now = Instant::now();
            if now >= deadline {
                let _ = tcflush(&self.tty_fd, QueueSelector::IFlush);
                break;
            }

            let wait = duration_to_timespec(deadline.saturating_duration_since(now));
            let mut fds = [PollFd::new(&self.tty_fd, PollFlags::IN)];
            match poll(&mut fds, Some(&wait)) {
                Err(Errno::INTR) => continue,
                Err(_) => break,
                Ok(0) => {
                    if Instant::now() >= deadline {
                        let _ = tcflush(&self.tty_fd, QueueSelector::IFlush);
                        break;
                    }
                    continue;
                }
                Ok(_) => {
                    let revents = fds[0].revents();
                    if !revents.contains(PollFlags::IN) {
                        if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
                            self.closed = true;
                            break;
                        }
                        continue;
                    }

                    // Read 1 byte at a time so we never read past the terminator.
                    let mut steps = 0usize;
                    while self.parser.is_discarding() {
                        if steps >= SHUTDOWN_CLOCK_CHECK_STRIDE {
                            if Instant::now() >= deadline {
                                let _ = tcflush(&self.tty_fd, QueueSelector::IFlush);
                                self.sync_discarding_state(Instant::now());
                                return;
                            }
                            steps = 0;
                        }
                        match rustix::io::read(&self.tty_fd, &mut one) {
                            Ok(1) => {
                                steps += 1;
                                // Discard any events if queue were somehow full
                                // (it cannot grow while discarding).
                                let _ = self.parser.feed(&one, Instant::now());
                            }
                            Ok(0) => {
                                if is_fd_hung_up(&self.tty_fd) {
                                    self.closed = true;
                                    self.sync_discarding_state(Instant::now());
                                    return;
                                }
                                break;
                            }
                            Ok(_) => break,
                            Err(Errno::AGAIN) => break,
                            Err(Errno::INTR) => {
                                steps += 1;
                                continue;
                            }
                            Err(_) => {
                                self.closed = true;
                                self.sync_discarding_state(Instant::now());
                                return;
                            }
                        }
                    }
                }
            }
        }

        self.sync_discarding_state(Instant::now());
    }

    #[cfg(test)]
    pub(crate) fn last_warning(&self) -> Option<InputError> {
        self.last_warning
    }

    #[cfg(test)]
    pub(crate) fn is_discarding(&self) -> bool {
        self.parser.is_discarding()
    }

    #[cfg(test)]
    pub(crate) fn discarding_for(&self, now: Instant) -> Option<Duration> {
        self.discard_started_at
            .map(|started| now.saturating_duration_since(started))
    }

    fn has_ready_event(&self) -> bool {
        self.pending_resize.is_some() || self.parser.has_events()
    }

    fn pop_ready_event(&mut self) -> Option<Event> {
        if let Some(resize) = self.pending_resize.take() {
            return Some(resize);
        }
        self.parser.pop()
    }

    fn can_flush_expired(&self) -> bool {
        self.unread_start == self.unread_end && self.parser.has_capacity()
    }

    fn feed_unread_buffer(&mut self, now: Instant) {
        if self.unread_start < self.unread_end && self.parser.has_capacity() {
            let consumed = self
                .parser
                .feed(&self.unread_buf[self.unread_start..self.unread_end], now);
            self.unread_start += consumed;
            if self.unread_start == self.unread_end {
                self.unread_start = 0;
                self.unread_end = 0;
            }
            self.sync_discarding_state(now);
        }
    }

    fn flush_expired_and_sync(&mut self, now: Instant) {
        self.parser.flush_expired(now);
        if let Some(warning) = self.parser.take_error() {
            self.last_warning = Some(warning);
        }
        self.sync_discarding_state(now);
    }

    fn sync_discarding_state(&mut self, now: Instant) {
        let current_gen = self.parser.discard_generation();
        if self.parser.is_discarding() {
            if current_gen != self.last_discard_generation {
                // A brand-new payload replaced an earlier one (possibly within
                // the same `feed()` call): drop any warning from the old payload.
                self.last_warning = None;
                let _ = self.parser.take_error();
                self.discard_started_at = Some(now);
                self.last_discard_generation = current_gen;
            } else if self.discard_started_at.is_none() {
                self.discard_started_at = Some(now);
            }
        } else {
            self.discard_started_at = None;
            // Drop any warning once the payload has ended so no stale warning lingers.
            self.last_warning = None;
            let _ = self.parser.take_error();
            self.last_discard_generation = current_gen;
        }

        if self.owner_id.is_some() {
            let effective_state = if self.unread_start < self.unread_end {
                self.parser
                    .probe_unread_discard_state(
                        &self.unread_buf[self.unread_start..self.unread_end],
                    )
                    .0
            } else {
                self.parser.discard_state()
            };
            STDOUT_DISCARD_STATE.store(effective_state.to_u8(), Ordering::Release);
        }
    }

    fn poll_once(&mut self, wait: Option<Duration>) -> io::Result<PollOutcome> {
        let ts = wait.map(duration_to_timespec);
        let mut fds = [
            PollFd::new(&self.tty_fd, PollFlags::IN),
            PollFd::new(&self.sig_read, PollFlags::IN),
        ];
        let ready = match poll(&mut fds, ts.as_ref()) {
            Ok(0) => return Ok(PollOutcome::Timeout),
            Ok(n) => n,
            Err(Errno::INTR) => return Ok(PollOutcome::Interrupted),
            Err(err) => return Err(io::Error::from(err)),
        };

        let _ = ready;
        let tty_revents = fds[0].revents();
        let sig_revents = fds[1].revents();

        if sig_revents.contains(PollFlags::IN) {
            self.handle_sigwinch();
        }

        if tty_revents.contains(PollFlags::IN) {
            self.read_tty_bounded()?;
        } else if tty_revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
            self.closed = true;
        }

        Ok(PollOutcome::Activity)
    }

    fn handle_sigwinch(&mut self) {
        // Always drain the self-pipe BEFORE querying the terminal size so a
        // resize arriving during the ioctl is never lost.
        let _ = drain_signal_pipe(&self.sig_read);
        if let Ok(ws) = tcgetwinsize(&self.tty_fd) {
            self.pending_resize = Some(Event::Resize {
                width: ws.ws_col,
                height: ws.ws_row,
            });
        }
    }

    /// Read from `tty_fd` within fixed byte and iteration budgets.
    ///
    /// Calls `flush_expired` only if the terminal was drained to empty
    /// (`EAGAIN` or non-HUP `0`), all bytes were fed, and the parser is not
    /// backpressured.
    fn read_tty_bounded(&mut self) -> io::Result<()> {
        let mut total_bytes = 0usize;
        let mut drained_to_empty = false;

        for _ in 0..MAX_READ_ITERS_PER_TURN {
            let now = Instant::now();
            self.feed_unread_buffer(now);
            if self.unread_start < self.unread_end || !self.parser.has_capacity() {
                break;
            }
            if total_bytes >= MAX_READ_BYTES_PER_TURN {
                break;
            }
            let max_chunk = (MAX_READ_BYTES_PER_TURN - total_bytes).min(READ_BUF_SIZE);
            match rustix::io::read(&self.tty_fd, &mut self.unread_buf[..max_chunk]) {
                Ok(0) => {
                    if is_fd_hung_up(&self.tty_fd) {
                        self.closed = true;
                        break;
                    }
                    // VMIN == 0, VTIME == 0 or Ctrl+D in canonical mode:
                    // treat identically to EAGAIN.
                    drained_to_empty = true;
                    break;
                }
                Ok(n) => {
                    total_bytes += n;
                    let consumed = self.parser.feed(&self.unread_buf[..n], now);
                    if consumed < n {
                        self.unread_start = consumed;
                        self.unread_end = n;
                        self.sync_discarding_state(now);
                        break;
                    }
                    self.sync_discarding_state(now);
                }
                Err(Errno::AGAIN) => {
                    drained_to_empty = true;
                    break;
                }
                Err(Errno::INTR) => continue,
                Err(Errno::IO | Errno::NXIO | Errno::BADF) => {
                    self.closed = true;
                    break;
                }
                Err(err) => return Err(io::Error::from(err)),
            }
        }

        if drained_to_empty && self.can_flush_expired() {
            self.flush_expired_and_sync(Instant::now());
        }

        Ok(())
    }
}

impl Drop for LinuxReader {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.sig_id);
        if let Some(id) = self.owner_id {
            STDOUT_DISCARD_STATE.store(0, Ordering::Release);
            let _ =
                STDOUT_DISCARD_OWNER.compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
}

fn drain_signal_pipe(sig_read: &OwnedFd) -> bool {
    let mut drained_any = false;
    let mut scratch = [0u8; 64];
    for _ in 0..MAX_SIGNAL_DRAIN_ITERS {
        match rustix::io::read(sig_read, &mut scratch) {
            Ok(0) => break,
            Ok(_) => {
                drained_any = true;
            }
            Err(Errno::AGAIN) => break,
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
    drained_any
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollOutcome {
    Timeout,
    Activity,
    Interrupted,
}

pub(crate) fn closed_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "terminal input closed (hang-up)",
    )
}

pub(crate) fn is_closure_io_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
    ) {
        return true;
    }
    matches!(
        err.raw_os_error(),
        Some(code)
            if code == Errno::IO.raw_os_error()
                || code == Errno::NXIO.raw_os_error()
                || code == Errno::BADF.raw_os_error()
    )
}

pub(crate) fn normalise_closure_error(err: io::Error) -> io::Error {
    if is_closure_io_error(&err) {
        closed_error()
    } else {
        err
    }
}

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: duration.as_secs().min(i64::MAX as u64) as _,
        tv_nsec: duration.subsec_nanos() as _,
    }
}

fn is_fd_hung_up(fd: &OwnedFd) -> bool {
    is_borrowed_fd_hung_up(fd.as_fd())
}

fn is_borrowed_fd_hung_up(fd: BorrowedFd<'_>) -> bool {
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    match poll(&mut fds, Some(&zero)) {
        Ok(_) => fds[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL),
        Err(Errno::BADF | Errno::IO | Errno::NXIO) => true,
        Err(_) => false,
    }
}

pub(crate) fn is_stdin_hung_up() -> bool {
    is_borrowed_fd_hung_up(stdin())
}

fn register_sigwinch_pipe() -> io::Result<(OwnedFd, SigId)> {
    let (read_end, write_end) =
        pipe_with(PipeFlags::NONBLOCK | PipeFlags::CLOEXEC).map_err(io::Error::from)?;
    let sig_id = signal_pipe::register(SIGWINCH, write_end)?;
    Ok((read_end, sig_id))
}

/// Open an independent non-blocking descriptor for the terminal input device.
///
/// Follows the procfs-independent opening order and descriptor identity
/// verification specified in `src/jab/mod.rs`. Performs zero heap allocations
/// so it is safe to call from the panic hook.
pub(crate) fn open_terminal_input() -> io::Result<OwnedFd> {
    open_terminal_input_for(stdin(), Some("/proc/self/fd/0"), "/dev/tty")
}

/// Testable core of terminal descriptor selection and identity verification.
pub(crate) fn open_terminal_input_for(
    stdin_fd: BorrowedFd<'_>,
    proc_fd_path: Option<&str>,
    dev_tty_path: &str,
) -> io::Result<OwnedFd> {
    if isatty(stdin_fd) {
        let is_ctty = match (tcgetsid(stdin_fd), getsid(None)) {
            (Ok(tty_sid), Ok(proc_sid)) => tty_sid == proc_sid,
            _ => false,
        };

        if is_ctty {
            match open_nonblocking_tty(dev_tty_path) {
                Ok(fd) => return Ok(fd),
                Err(err) if is_closure_io_error(&err) => return Err(closed_error()),
                Err(_) => {}
            }
        }

        let expected = fstat(stdin_fd).map_err(io::Error::from)?;
        if FileType::from_raw_mode(expected.st_mode) != FileType::CharacterDevice {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stdin is not a character device",
            ));
        }

        let mut proc_err = None;
        if let Some(proc_path) = proc_fd_path {
            match open_and_verify(proc_path, &expected) {
                Ok(fd) => return Ok(fd),
                Err(err) if is_closure_io_error(&err) => return Err(closed_error()),
                Err(err) => proc_err = Some(err),
            }
        }

        if is_unix98_pty_major(major(expected.st_rdev)) {
            let mut path_buf = [0u8; 32];
            let pts_path = format_pts_path(minor(expected.st_rdev), &mut path_buf);
            match open_and_verify(pts_path, &expected) {
                Ok(fd) => return Ok(fd),
                Err(err) if is_closure_io_error(&err) || is_borrowed_fd_hung_up(stdin_fd) => {
                    return Err(closed_error());
                }
                Err(pts_err) => {
                    // Prefer PermissionDenied from /proc/self/fd/0 if /dev/pts
                    // failed only because devpts is absent or mismatched.
                    if let Some(pe) = proc_err {
                        if pe.kind() == io::ErrorKind::PermissionDenied
                            && pts_err.kind() != io::ErrorKind::PermissionDenied
                        {
                            return Err(pe);
                        }
                    }
                    return Err(pts_err);
                }
            }
        }

        if is_borrowed_fd_hung_up(stdin_fd) {
            return Err(closed_error());
        }

        return Err(proc_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "cannot reopen non-controlling terminal descriptor without procfs",
            )
        }));
    }

    if let Ok(st) = fstat(stdin_fd) {
        if FileType::from_raw_mode(st.st_mode) == FileType::CharacterDevice
            && is_borrowed_fd_hung_up(stdin_fd)
        {
            return Err(closed_error());
        }
    }

    open_nonblocking_tty(dev_tty_path)
}

fn is_unix98_pty_major(major_num: u32) -> bool {
    (136..=143).contains(&major_num)
}

/// Format `/dev/pts/<minor>` into a stack buffer with zero heap allocation.
fn format_pts_path(mut minor_num: u32, buf: &mut [u8; 32]) -> &str {
    const PREFIX: &[u8] = b"/dev/pts/";
    buf[..PREFIX.len()].copy_from_slice(PREFIX);
    let mut digits = [0u8; 10];
    let mut dlen = 0usize;
    if minor_num == 0 {
        digits[0] = b'0';
        dlen = 1;
    } else {
        while minor_num > 0 {
            digits[dlen] = b'0' + (minor_num % 10) as u8;
            minor_num /= 10;
            dlen += 1;
        }
    }
    let mut pos = PREFIX.len();
    for i in (0..dlen).rev() {
        buf[pos] = digits[i];
        pos += 1;
    }
    std::str::from_utf8(&buf[..pos]).expect("ASCII /dev/pts/<minor> path")
}

fn open_nonblocking_tty(path: &str) -> io::Result<OwnedFd> {
    let fd = open(path, OPEN_FLAGS, Mode::empty()).map_err(io::Error::from)?;
    if !isatty(&fd) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reopened descriptor is not a terminal",
        ));
    }
    Ok(fd)
}

fn open_and_verify(path: &str, expected: &Stat) -> io::Result<OwnedFd> {
    let fd = open(path, OPEN_FLAGS, Mode::empty()).map_err(io::Error::from)?;
    verify_same_tty_device(&fd, expected)?;
    Ok(fd)
}

fn verify_same_tty_device(opened: &OwnedFd, expected: &Stat) -> io::Result<()> {
    let actual = fstat(opened).map_err(io::Error::from)?;
    let is_chr = FileType::from_raw_mode(actual.st_mode) == FileType::CharacterDevice;
    if is_chr
        && actual.st_dev == expected.st_dev
        && actual.st_rdev == expected.st_rdev
        && actual.st_ino == expected.st_ino
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reopened terminal descriptor does not match stdin device identity",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use rustix::fs::{OFlags, fcntl_getfl};
    use rustix::io::{FdFlags, fcntl_getfd};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize};

    use super::*;
    use crate::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::jab::parser::{ESC_TIMEOUT, MAX_EVENTS};

    struct TestPty {
        master: File,
        slave: OwnedFd,
        slave_path: String,
    }

    impl TestPty {
        fn new() -> Self {
            let master_fd = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
                .expect("openpt");
            grantpt(&master_fd).expect("grantpt");
            unlockpt(&master_fd).expect("unlockpt");
            let slave_path = ptsname(&master_fd, Vec::new())
                .expect("ptsname")
                .into_string()
                .expect("utf-8 ptsname");
            // Open slave in blocking mode (like normal stdin) and put it in raw mode.
            let slave = open(
                &slave_path,
                OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .expect("open slave");
            let mut termios = tcgetattr(&slave).expect("tcgetattr");
            termios.make_raw();
            tcsetattr(&slave, OptionalActions::Now, &termios).expect("tcsetattr");
            Self {
                master: File::from(master_fd),
                slave,
                slave_path,
            }
        }

        fn open_reader(&self) -> LinuxReader {
            let fd = open(&self.slave_path, OPEN_FLAGS, Mode::empty()).expect("open nonblock tty");
            LinuxReader::from_owned_fd(fd, false).expect("LinuxReader::from_owned_fd")
        }

        fn write_all(&mut self, bytes: &[u8]) {
            self.master.write_all(bytes).expect("write to pty master");
            self.master.flush().expect("flush pty master");
        }
    }

    fn pty_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn count_open_fds() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .expect("read /proc/self/fd")
            .count()
    }

    #[test]
    fn descriptor_selection_flags_identity_missing_procfs_and_redirected_stdin() {
        let pty = TestPty::new();

        // Missing procfs: falls back to /dev/pts/<minor> and verifies identity.
        let fd = open_terminal_input_for(
            pty.slave.as_fd(),
            Some("/nonexistent/proc/self/fd/0"),
            "/nonexistent/dev/tty",
        )
        .expect("should fall back to /dev/pts/<minor>");

        // Opened fd has O_NONBLOCK and O_CLOEXEC.
        let fl = fcntl_getfl(&fd).expect("fcntl_getfl");
        assert!(
            fl.contains(OFlags::NONBLOCK),
            "reopened fd must be O_NONBLOCK"
        );
        let fd_flags = fcntl_getfd(&fd).expect("fcntl_getfd");
        assert!(
            fd_flags.contains(FdFlags::CLOEXEC),
            "reopened fd must be O_CLOEXEC"
        );

        // Original stdin/slave fd MUST remain blocking (no O_NONBLOCK mutation).
        let orig_fl = fcntl_getfl(&pty.slave).expect("fcntl_getfl slave");
        assert!(
            !orig_fl.contains(OFlags::NONBLOCK),
            "original stdin fd must stay blocking"
        );

        // Identity verification rejects a different PTY slave.
        let other = TestPty::new();
        let other_stat = fstat(&other.slave).expect("fstat other");
        assert!(verify_same_tty_device(&fd, &other_stat).is_err());

        // Redirected stdin (pipe) falls back to /dev/tty path.
        let (pipe_r, _pipe_w) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        let via_tty = open_terminal_input_for(pipe_r.as_fd(), None, &pty.slave_path)
            .expect("redirected stdin should open /dev/tty");
        assert!(isatty(&via_tty));

        // Redirected stdin with no /dev/tty returns a clear error (never falls back to stdin).
        let err = open_terminal_input_for(pipe_r.as_fd(), None, "/nonexistent/dev/tty")
            .expect_err("must fail cleanly without tty");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn idle_and_active_input_pty_closure_returns_eof_without_spinning() {
        let _guard = pty_test_guard();
        // 1. Idle closure.
        let pty = TestPty::new();
        let mut reader = pty.open_reader();
        let master = pty.master;
        let _slave = pty.slave;
        drop(master);

        let start = Instant::now();
        let err = reader
            .poll_event(Duration::from_secs(5))
            .expect_err("idle hang-up must return error");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "idle hang-up took {:?}",
            start.elapsed()
        );
        // Subsequent calls fail immediately without retrying.
        assert_eq!(
            reader.read_event().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );

        // 2. Active-input closure: keys read while active, then master closes
        // mid-stream and the reader exits promptly with UnexpectedEof.
        let mut pty2 = TestPty::new();
        let mut reader2 = pty2.open_reader();
        pty2.write_all(b"xy");
        assert_eq!(
            reader2.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('x')))
        );
        assert_eq!(
            reader2.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('y')))
        );
        let master2 = pty2.master;
        let _slave2 = pty2.slave;
        drop(master2);

        let start2 = Instant::now();
        let err2 = reader2
            .read_event()
            .expect_err("active-input hang-up must return error");
        assert_eq!(err2.kind(), io::ErrorKind::UnexpectedEof);
        assert!(start2.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn incomplete_ansi_utf8_keyboard_mouse_and_timed_polling() {
        let _guard = pty_test_guard();
        let mut pty = TestPty::new();
        let mut reader = pty.open_reader();

        // Idle timed poll respects timeout cleanly.
        let t0 = Instant::now();
        assert!(!reader.poll_event(Duration::from_millis(40)).unwrap());
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(30),
            "too fast: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(300),
            "too slow: {elapsed:?}"
        );

        // Zero-timeout poll returns immediately when idle.
        let t1 = Instant::now();
        assert!(!reader.poll_event(Duration::ZERO).unwrap());
        assert!(t1.elapsed() < Duration::from_millis(50));

        // Split ANSI CSI sequence + split 4-byte UTF-8 + SGR mouse.
        pty.write_all(b"\x1b[1;");
        assert!(!reader.poll_event(Duration::from_millis(15)).unwrap());
        pty.write_all(b"5C\xf0\x9f");
        assert!(reader.poll_event(Duration::from_millis(100)).unwrap());
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::ctrl(),
            })
        );
        pty.write_all(b"\x90\xa2\x1b[<0;12;4M");
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('🐢')))
        );
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Press(MouseButton::Left),
                x: 11,
                y: 3,
                modifiers: KeyModifiers::NONE,
            })
        );

        // Lone Esc resolves after ESC_TIMEOUT.
        pty.write_all(b"\x1b");
        assert!(
            reader
                .poll_event(ESC_TIMEOUT + Duration::from_millis(100))
                .unwrap()
        );
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Esc))
        );

        // Blocking read_event wakes promptly when input arrives from another thread.
        let mut master = pty.master;
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            master.write_all(b"q").unwrap();
            master.flush().unwrap();
            master
        });
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('q')))
        );
        let _master = writer.join().unwrap();
    }

    #[test]
    fn sigwinch_delivers_resize_event() {
        let _guard = pty_test_guard();
        let pty = TestPty::new();
        tcsetwinsize(
            &pty.master,
            Winsize {
                ws_row: 37,
                ws_col: 119,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("tcsetwinsize");
        let mut reader = pty.open_reader();

        signal_hook::low_level::raise(SIGWINCH).expect("raise SIGWINCH");
        assert!(reader.poll_event(Duration::from_millis(200)).unwrap());
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Resize {
                width: 119,
                height: 37,
            }
        );
    }

    #[test]
    fn backpressure_and_continuous_paste_flood_stay_bounded() {
        let _guard = pty_test_guard();
        // 1. Backpressure past MAX_EVENTS loses zero valid keys.
        let mut pty = TestPty::new();
        let mut reader = pty.open_reader();
        let total = MAX_EVENTS + 150;
        let payload = vec![b'a'; total];
        pty.write_all(&payload);

        let mut received = 0usize;
        while received < total {
            assert!(reader.poll_event(Duration::from_millis(200)).unwrap());
            assert_eq!(
                reader.read_event().unwrap(),
                Event::Key(KeyEvent::new(KeyCode::Char('a')))
            );
            received += 1;
        }
        assert_eq!(received, total);

        // 2. Continuous uninterrupted malformed paste flood: poll_event still
        // returns by its timeout and never turns the payload into typing.
        let mut pty2 = TestPty::new();
        let mut reader2 = pty2.open_reader();
        pty2.write_all(b"\x1b[200~");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_writer = Arc::clone(&stop);
        let mut master = pty2.master;
        let writer = thread::spawn(move || {
            let chunk = [b'x'; 256];
            while !stop_writer.load(Ordering::Relaxed) {
                if master.write_all(&chunk).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            master
        });

        let t0 = Instant::now();
        let ready = reader2.poll_event(Duration::from_millis(50)).unwrap();
        let elapsed = t0.elapsed();
        assert!(!ready, "flooded paste must not produce events");
        assert!(reader2.is_discarding());
        assert!(reader2.discarding_for(Instant::now()).is_some());
        assert!(
            elapsed < Duration::from_millis(250),
            "poll_event starved under flood: {elapsed:?}"
        );

        stop.store(true, Ordering::Relaxed);
        let mut master = writer.join().unwrap();
        master.write_all(b"\x1b[201~k").unwrap();
        master.flush().unwrap();
        assert!(reader2.poll_event(Duration::from_millis(200)).unwrap());
        assert_eq!(
            reader2.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        assert!(!reader2.is_discarding());
        assert_eq!(reader2.last_warning(), None);
    }

    #[test]
    fn repeated_session_creation_and_destruction_leaks_no_fds() {
        let _guard = pty_test_guard();
        let pty = TestPty::new();
        // Warm up once, then measure fd count before and after 50 sessions.
        {
            let _r = pty.open_reader();
        }
        let before = count_open_fds();
        for _ in 0..50 {
            let mut reader = pty.open_reader();
            assert!(!reader.poll_event(Duration::ZERO).unwrap());
        }
        let after = count_open_fds();
        assert_eq!(
            before, after,
            "open fd count changed from {before} to {after}"
        );
    }

    #[test]
    fn shutdown_draining_is_conditional_bounded_and_preserves_typeahead() {
        let _guard = pty_test_guard();
        // 1. Normal exit (not discarding): type-ahead stays unread in the PTY.
        let mut pty = TestPty::new();
        let mut reader = pty.open_reader();
        pty.write_all(b"ls\r");
        thread::sleep(Duration::from_millis(10));
        reader.drain_incomplete_payload(SHUTDOWN_DRAIN_LIMIT);
        drop(reader);
        let mut check = [0u8; 8];
        let n = rustix::io::read(&pty.slave, &mut check).expect("read remaining typeahead");
        assert_eq!(&check[..n], b"ls\r");

        // 2. Mid-paste exit where terminator arrives: stops right at `\x1b[201~`
        // without reading or flushing the trailing byte `'Z'`.
        let mut pty2 = TestPty::new();
        let mut reader2 = pty2.open_reader();
        pty2.write_all(b"\x1b[200~secret");
        assert!(!reader2.poll_event(Duration::from_millis(20)).unwrap());
        assert!(reader2.is_discarding());

        pty2.write_all(b"more\x1b[201~Z");
        thread::sleep(Duration::from_millis(10));
        reader2.drain_incomplete_payload(SHUTDOWN_DRAIN_LIMIT);
        assert!(!reader2.is_discarding());
        drop(reader2);
        let mut after_end = [0u8; 8];
        let n2 = rustix::io::read(&pty2.slave, &mut after_end).expect("read byte after paste end");
        assert_eq!(&after_end[..n2], b"Z");

        // 3. Mid-paste exit where terminator never arrives: bounded by limit
        // and flushes unread input via TCIFLUSH.
        let mut pty3 = TestPty::new();
        let mut reader3 = pty3.open_reader();
        pty3.write_all(b"\x1b[200~never_ends");
        assert!(!reader3.poll_event(Duration::from_millis(20)).unwrap());
        assert!(reader3.is_discarding());

        let limit = Duration::from_millis(60);
        let t0 = Instant::now();
        reader3.drain_incomplete_payload(limit);
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(50),
            "too fast: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_millis(300), "hung: {elapsed:?}");
    }

    #[test]
    fn regression_s2_reopen_preserves_pending_resize_across_caught_panic() {
        let _guard = pty_test_guard();
        let pty = TestPty::new();
        tcsetwinsize(
            &pty.master,
            Winsize {
                ws_row: 30,
                ws_col: 100,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("tcsetwinsize");
        let mut reader = pty.open_reader();

        // Latch a pending resize event before the caught panic.
        signal_hook::low_level::raise(SIGWINCH).expect("raise SIGWINCH");
        assert!(reader.poll_event(Duration::from_millis(200)).unwrap());

        // Simulate caught-panic resume by reopening with a fresh PTY fd.
        assert!(reader.pending_resize.is_some());
        let fresh_fd = open(&pty.slave_path, OPEN_FLAGS, Mode::empty()).expect("open fresh fd");
        reader
            .reopen_preserving_parser_with_fd(fresh_fd)
            .expect("reopen_preserving_parser_with_fd");
        assert!(
            reader.poll_event(Duration::ZERO).unwrap(),
            "reopen_preserving_parser dropped pending_resize"
        );
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Resize {
                width: 100,
                height: 30,
            }
        );

        // Also verify a SIGWINCH queued in the old pipe right before reopen is preserved.
        tcsetwinsize(
            &pty.master,
            Winsize {
                ws_row: 42,
                ws_col: 120,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("tcsetwinsize 2");
        signal_hook::low_level::raise(SIGWINCH).expect("raise SIGWINCH 2");
        thread::sleep(Duration::from_millis(10));
        let fresh_fd2 = open(&pty.slave_path, OPEN_FLAGS, Mode::empty()).expect("open fresh fd 2");
        reader
            .reopen_preserving_parser_with_fd(fresh_fd2)
            .expect("reopen_preserving_parser_with_fd 2");
        assert!(reader.poll_event(Duration::ZERO).unwrap());
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Resize {
                width: 120,
                height: 42,
            }
        );
    }

    #[test]
    fn regression_reopening_closed_pty_normalises_to_unexpected_eof() {
        let _guard = pty_test_guard();
        let pty = TestPty::new();
        let slave = pty.slave;
        drop(pty.master);

        let err = open_terminal_input_for(
            slave.as_fd(),
            Some("/nonexistent/proc/self/fd/0"),
            "/nonexistent/dev/tty",
        )
        .expect_err("reopening closed PTY must fail");
        assert_eq!(
            err.kind(),
            io::ErrorKind::UnexpectedEof,
            "expected UnexpectedEof, got {err:?}"
        );
    }

    #[test]
    fn regression_s4_shutdown_accounts_for_incomplete_payload_in_unread_buf() {
        let _guard = pty_test_guard();
        let mut pty = TestPty::new();
        let mut reader = pty.open_reader();

        // Fill parser event queue to MAX_EVENTS and append an incomplete paste
        // in the same write so the paste sits in unread_buf under backpressure.
        let mut burst = vec![b'a'; MAX_EVENTS];
        burst.extend_from_slice(b"\x1b[200~secret");
        pty.write_all(&burst);

        assert!(reader.poll_event(Duration::from_millis(200)).unwrap());
        assert!(
            !reader.is_discarding(),
            "paste should still be in unread_buf"
        );
        assert!(reader.unread_start < reader.unread_end);

        // Now the rest of the paste + terminator + trailing 'Z' arrive in kernel.
        pty.write_all(b"more\x1b[201~Z");
        thread::sleep(Duration::from_millis(15));

        reader.drain_incomplete_payload(SHUTDOWN_DRAIN_LIMIT);
        drop(reader);

        let mut remaining = [0u8; 32];
        let n = rustix::io::read(&pty.slave, &mut remaining).expect("read remaining");
        assert_eq!(
            &remaining[..n],
            b"Z",
            "incomplete paste in unread_buf was not drained from kernel"
        );
    }

    #[test]
    fn regression_stale_warning_clears_when_new_payload_starts_in_same_feed() {
        let _guard = pty_test_guard();
        let mut pty = TestPty::new();
        let mut reader = pty.open_reader();

        // Enter paste and simulate stall warning.
        pty.write_all(b"\x1b[200~stalled");
        assert!(!reader.poll_event(Duration::from_millis(20)).unwrap());
        assert!(reader.is_discarding());

        let stalled_at =
            Instant::now() + crate::jab::parser::DISCARD_STALL_TIMEOUT + Duration::from_secs(1);
        reader.flush_expired_and_sync(stalled_at);
        assert_eq!(reader.last_warning(), Some(InputError::UnterminatedPaste));

        // End payload 1 and immediately start payload 2 in the SAME write/feed.
        pty.write_all(b"\x1b[201~\x1b[200~second");
        assert!(!reader.poll_event(Duration::from_millis(20)).unwrap());
        assert!(reader.is_discarding());
        assert_eq!(
            reader.last_warning(),
            None,
            "stale warning from first payload lingered into second payload"
        );
    }

    #[test]
    fn regression_multiple_stdout_readers_do_not_clobber_panic_discard_state() {
        let _guard = pty_test_guard();
        let mut pty1 = TestPty::new();
        let pty2 = TestPty::new();

        let fd1 = open(&pty1.slave_path, OPEN_FLAGS, Mode::empty()).unwrap();
        let mut r1 = LinuxReader::from_owned_fd(fd1, true).unwrap();

        pty1.write_all(b"\x1b[200~active_paste");
        assert!(!r1.poll_event(Duration::from_millis(20)).unwrap());
        assert!(stdout_session_is_discarding());

        // A second stdout-tracking reader opens and drops while r1 is active.
        let fd2 = open(&pty2.slave_path, OPEN_FLAGS, Mode::empty()).unwrap();
        let r2 = LinuxReader::from_owned_fd(fd2, true).unwrap();
        assert!(
            stdout_session_is_discarding(),
            "opening second reader clobbered active discarding state"
        );
        drop(r2);
        assert!(
            stdout_session_is_discarding(),
            "dropping second reader clobbered active discarding state"
        );

        drop(r1);
        assert!(!stdout_session_is_discarding());
    }

    #[test]
    fn regression_slice3_panic_drain_never_flushes_unseen_terminator_at_deadline() {
        let _guard = pty_test_guard();
        let mut pty = TestPty::new();
        let fd = open(&pty.slave_path, OPEN_FLAGS, Mode::empty()).expect("open nonblock tty");

        // Queue payload + terminator + trailing key 'Z' in the kernel, then run
        // the panic-hook drainer with Duration::ZERO so the deadline is already
        // expired on entry. It must sweep up to the terminator without blindly
        // calling TCIFLUSH, report finished_cleanly = true, and preserve 'Z'.
        pty.write_all(b"hostile rm -rf /\r\x1b[201~Z");
        thread::sleep(Duration::from_millis(10));

        let (final_state, finished_cleanly) = drain_fd_discard_state(
            &fd,
            DiscardState::BracketedPaste { end_matched: 0 },
            Duration::ZERO,
        );
        assert!(
            finished_cleanly,
            "terminator in kernel was lost at deadline"
        );
        assert_eq!(final_state, DiscardState::None);

        let mut trailing = [0u8; 8];
        let n = rustix::io::read(&fd, &mut trailing).expect("read trailing key");
        assert_eq!(&trailing[..n], b"Z");
    }

    #[test]
    fn regression_slice3_unread_buf_syncs_partial_terminator_progress_after_panic() {
        let _guard = pty_test_guard();
        let mut pty = TestPty::new();
        let fd = open(&pty.slave_path, OPEN_FLAGS, Mode::empty()).expect("open nonblock tty");
        let mut reader = LinuxReader::from_owned_fd(fd, true).expect("reader");

        // Fill MAX_EVENTS (256) so 'b' + incomplete paste sit in unread_buf.
        let mut burst = vec![b'a'; MAX_EVENTS];
        burst.extend_from_slice(b"b\x1b[200~part1");
        pty.write_all(&burst);
        assert!(reader.poll_event(Duration::from_millis(200)).unwrap());
        assert!(!reader.is_discarding());

        // Simulate the panic hook consuming `\x1b[20` (4 of 6 terminator bytes)
        // from the kernel before hitting its deadline.
        STDOUT_DISCARD_STATE.store(
            DiscardState::BracketedPaste { end_matched: 4 }.to_u8(),
            Ordering::Release,
        );
        let fresh_fd = open(&pty.slave_path, OPEN_FLAGS, Mode::empty()).expect("fresh fd");
        reader
            .reopen_preserving_parser_with_fd(fresh_fd)
            .expect("reopen");

        // Now only the remaining `1~k` arrives from the kernel.
        pty.write_all(b"1~k");

        for _ in 0..MAX_EVENTS {
            assert_eq!(
                reader.read_event().unwrap(),
                Event::Key(KeyEvent::new(KeyCode::Char('a')))
            );
        }
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('b')))
        );
        assert!(
            reader.poll_event(Duration::from_millis(200)).unwrap(),
            "parser lost partial-terminator sync for buffered paste"
        );
        assert_eq!(
            reader.read_event().unwrap(),
            Event::Key(KeyEvent::new(KeyCode::Char('k')))
        );
        drop(reader);
    }
}
