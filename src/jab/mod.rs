//! Jab: Bruiser's independent terminal input subsystem.
//!
//! Kept internally modular and free of rendering, buffer, or backend
//! dependencies so it can be tested in complete isolation and, if ever needed,
//! extracted cleanly.
//!
//! # Status
//!
//! - **Slice 1 (implemented):** pure, incremental, bounded parser in [`parser`].
//!   Nothing in Bruiser uses it yet; Crossterm still reads all input.
//! - **Slice 2 (proposed design only — not yet implemented):** Linux
//!   non-blocking descriptor reader and signal/poll integration.
//!
//! # Verification still owed
//!
//! The final JAB-4 correction (recognised payloads never time out into typing,
//! and [`parser::InputError`]) was written by Claude, which also wrote its
//! regression tests and carried out its final verification. That is not an
//! independent check. Someone other than its author must verify it during later
//! acceptance testing, before Jab replaces Crossterm's reader.
//!
//! # Proposed Slice 2 descriptor design (not yet implemented)
//!
//! To keep `stdin` and `stdout` blocking while polling terminal input without
//! risking `O_NONBLOCK` side effects on shared file descriptions, Slice 2 will
//! reopen the terminal input device into an independent file description:
//!
//! 1. **Always pass `O_NOCTTY`:**
//!    Every `open()` uses `O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY`.
//!    Omitting `O_NOCTTY` can accidentally make the reopened terminal the
//!    process's controlling terminal, altering `SIGHUP` and `SIGINT` delivery.
//!
//! 2. **Procfs-independent opening order:**
//!    Do not depend solely on `/proc/self/fd/0`, `/dev/stdin`, `/dev/fd/0`, or
//!    `ttyname` (which reads `/proc`), because those fail without procfs and
//!    path-based reopens can also fail with `EACCES` after `su`:
//!
//!    - If `stdin` is a TTY (`isatty(0)`) and `tcgetsid(0) == getsid(0)`:
//!      open `/dev/tty` directly.
//!    - If `stdin` is a different TTY (not the controlling terminal):
//!      try `/proc/self/fd/0`, then fall back to `/dev/pts/<minor>` derived
//!      from `fstat(0)`'s `st_rdev` minor number on Linux `devpts`.
//!    - If `stdin` is not a TTY:
//!      open `/dev/tty`.
//!    - If none succeeds:
//!      return a clear `io::Error` rather than falling back to a silent
//!      blocking read on `stdin` or toggling `O_NONBLOCK` on fd 0.
//!
//! 3. **Descriptor identity verification:**
//!    When reopening by path (`/proc/self/fd/0` or `/dev/pts/<minor>`), call
//!    `fstat` on the newly opened descriptor and verify that it is a character
//!    device (`S_IFCHR`) with the same `(st_dev, st_rdev)` (and `st_ino` where
//!    applicable) as `stdin`. Reject and close immediately if verification
//!    fails, closing TOCTOU races and preventing attachment to the wrong PTY.
//!
//! 4. **Ownership and lifecycle management:**
//!    - Hold the descriptor as `Option<OwnedFd>` owned by the Linux backend.
//!    - Open in `enter()`, and drop/close it in `leave()` and on every error
//!      path so the terminal observes the application disconnecting.
//!    - Because the panic hook in `src/terminal.rs` invokes `leave()` on a
//!      fresh backend instance (which does not own the live reader's `OwnedFd`),
//!      a subsequent `enter()` must drop/replace any prior `OwnedFd`.
//!    - Call `parser.reset()` when a new session starts, but not when resuming
//!      after a caught panic (requirement 5 below).
//!
//! 5. **Telling hang-up from "nothing to read":**
//!    With `O_NONBLOCK`, an idle terminal returns `EAGAIN` when `VMIN >= 1`, but
//!    `read() == 0` when `VMIN == 0` and `VTIME == 0`. In canonical mode, `0` can
//!    also mean a typed `Ctrl+D`. Raw mode sets `VMIN = 1`, but another process
//!    sharing the terminal can change that, so `0` alone is not proof of
//!    hang-up:
//!
//!    - `read() == 0`: call `poll()` on the descriptor with a zero timeout. If it
//!      reports `POLLHUP`, the terminal is closed. Otherwise there was nothing to
//!      read: treat it exactly like `EAGAIN`.
//!    - `EIO` or `ENXIO`, on read or reopen: the terminal is closed.
//!    - `EINTR`: retry within the same read budget.
//!    - Once closed, return a clear `io::Error`; never retry in a spin loop.
//!
//! 6. **Single-reader discipline, bounded processing and expiry:**
//!    - Only Jab reads from the terminal on Linux; never call
//!      `crossterm::event` or `cursor::position()` on Linux because the kernel
//!      TTY input queue is shared across descriptors.
//!    - Give each turn a fixed byte and iteration budget, so continuous input
//!      cannot starve rendering or timers.
//!    - Call `parser.flush_expired(now)` only in a turn where the terminal has
//!      been read until it was empty (`EAGAIN`, or the equivalent `0` above), all
//!      of those bytes have been fed, and the parser is not backpressured.
//!    - If the budget runs out first, do not expire anything in that turn: bytes
//!      may still be waiting in the kernel, and the next turn reads them first.
//!      Otherwise a slow application would split a sequence that had already
//!      arrived.
//!
//! # Outstanding Slice 2 requirements (none implemented)
//!
//! Slice 1 provides only the parser behaviour these rely on: a recognised
//! payload is discarded until it ends, and [`parser::Parser::take_error`] reports
//! one [`parser::InputError`] when it stalls. Everything below is still to be
//! built.
//!
//! 1. **Uninterrupted malformed input:**
//!    While bytes keep arriving inside an unterminated payload, the parser
//!    reports neither events nor an error, however long that lasts.
//!    - `poll_event` must still return by its timeout, so the application can
//!      redraw and can quit by means other than the keyboard.
//!    - The reader should track how long discarding has lasted. That may produce a
//!      warning, but must never turn the payload back into typing. It needs a
//!      small "is discarding" query, which the parser does not have yet.
//!
//! 2. **Leaving during an incomplete payload:**
//!    If the application exits part-way through a paste, the shell can run the
//!    rest as commands. This applies to every exit, not only one that follows an
//!    [`parser::InputError`].
//!    - On a normal exit, with no payload incomplete, `leave()` must neither
//!      drain nor flush: input typed ahead belongs to whatever runs next.
//!    - If a payload is incomplete, `leave()` stays in raw mode and keeps
//!      discarding until the terminator or a fixed total time limit, whichever
//!      comes first. The limit must hold even if bytes never stop arriving.
//!    - If the terminator arrives, stop there and do not flush. Avoid reading
//!      past it, because bytes that have been read cannot be given back.
//!    - Only if the limit passes first, flush unread input
//!      (`tcflush(TCIFLUSH)`) before restoring the terminal. This can also drop
//!      genuine typing, which cannot be told apart from payload at that point.
//!    - Flushing alone is not enough: it removes only what has already arrived.
//!
//!    **Remaining limitation:** this reduces the risk and cannot remove it. A
//!    payload that arrives after the limit still reaches the shell, as does one
//!    whose application is killed (`SIGKILL`), aborts, or exits without calling
//!    `leave()`.
//!
//! 3. **Recoverable warnings are not fatal errors:**
//!    An [`parser::InputError`] is a warning: the terminal still works and the
//!    parser is still discarding safely. Many applications stop at any
//!    `io::Error`, which would lead straight to the problem in requirement 2.
//!    - Do not return it from `poll_event` or `read_event` as an `io::Error`.
//!      Keep that for real failures, such as a closed terminal.
//!    - Keep the public API as it is where possible. `Event` is not
//!      `#[non_exhaustive]`, so a new variant would break applications that match
//!      every event. Keep the warning internal by default; any public way to read
//!      it must be additive and needs separate approval.
//!
//! 4. **No stale warnings:**
//!    The parser keeps an unread error even if the payload then ends. The reader
//!    must take it in the turn that `flush_expired` reports it, and drop it once
//!    the payload has ended.
//!
//! 5. **Panics during an incomplete payload:**
//!    - Resuming after a caught panic must keep the parser's discarding state.
//!      Calling `parser.reset()` there would turn the rest into key presses.
//!    - Cleaning up in the panic hook is a separate, unsolved problem. The hook
//!      calls `leave()` on a fresh backend, so it cannot see whether the live
//!      parser is mid-payload, and it restores the terminal before unwinding
//!      reaches the live backend. With `panic = "abort"`, nothing runs after the
//!      hook. Slice 2 must choose an approach, for example process-wide state the
//!      hook can read without blocking, or document that panics are not covered.

pub(crate) mod parser;
