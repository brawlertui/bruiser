//! Jab: Bruiser's independent terminal input subsystem.
//!
//! Kept internally modular and free of rendering, buffer, or backend
//! dependencies so it can be tested in complete isolation and, if ever needed,
//! extracted cleanly.
//!
//! # Status
//!
//! - **Slice 1 (implemented):** pure, incremental, bounded parser in [`parser`].
//! - **Slice 2 (implemented):** Linux non-blocking descriptor reader,
//!   `SIGWINCH` self-pipe integration, bounded shutdown draining, in-process
//!   unread carryover, and lock-free, allocation-free panic-hook draining in
//!   [`linux`], wired into Bruiser's Linux [`crate::CrosstermBackend`]. Other
//!   platforms still use Crossterm's reader.
//!
//! # Slice 2 design (implemented)
//!
//! To keep `stdin` and `stdout` blocking while polling terminal input without
//! risking `O_NONBLOCK` side effects on shared file descriptions, [`linux`]
//! reopens the terminal input device into an independent file description:
//!
//! 1. **Always pass `O_NOCTTY`:**
//!    Every `open()` uses `O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY`.
//!    Omitting `O_NOCTTY` can accidentally make the reopened terminal the
//!    process's controlling terminal, altering `SIGHUP` and `SIGINT` delivery.
//!
//! 2. **Procfs-independent opening order (allocation-free):**
//!    - If `stdin` is a TTY (`isatty(0)`) and `tcgetsid(0) == getsid(0)`:
//!      open `/dev/tty` directly.
//!    - If `stdin` is a different TTY (not the controlling terminal):
//!      try `/proc/self/fd/0`, then (for Unix98 PTY majors `136..=143`) fall
//!      back to `/dev/pts/<minor>` formatted into a stack buffer.
//!    - If `stdin` is not a TTY:
//!      open `/dev/tty`.
//!    - If none succeeds:
//!      return an explicit `io::Error` rather than falling back to a blocking
//!      read on `stdin` or mutating `O_NONBLOCK` on fd 0.
//!
//!    **Known compatibility limitation (B2):** On Linux, `open()` on
//!    `/proc/self/fd/0` or `/dev/pts/<minor>` re-checks DAC permissions on the
//!    underlying PTY inode. When `stdin` is a TTY that is *not* the process's
//!    controlling terminal (so `/dev/tty` cannot be used) and the current
//!    effective UID lacks read permission on that PTY inode (for example,
//!    certain `su` or inherited-descriptor setups without a controlling
//!    terminal), Jab returns an explicit `io::Error` (`PermissionDenied` or
//!    `NotFound`) instead of falling back to blocking `stdin`. Guaranteed
//!    bounded non-blocking input is a fundamental Jab requirement and Linux
//!    provides no safe way to obtain an independent non-blocking file
//!    description from an already-open TTY fd without `open()`.
//!
//! 3. **Descriptor identity verification:**
//!    When reopening by path (`/proc/self/fd/0` or `/dev/pts/<minor>`), `fstat`
//!    verifies that the newly opened descriptor is a character device
//!    (`S_IFCHR`) with the same `(st_dev, st_rdev, st_ino)` as `stdin`,
//!    closing TOCTOU races and preventing attachment to the wrong PTY.
//!
//! 4. **Ownership, boxing, and lifecycle management:**
//!    - [`crate::CrosstermBackend`] holds `Option<Box<LinuxReader>>` so the
//!      backend stays small on the stack (including inside the panic hook).
//!    - Opened in `enter()`, drained and dropped in `leave()` and on error
//!      paths.
//!    - A single atomic owner claim (`STDOUT_DISCARD_OWNER`) ensures concurrent
//!      `CrosstermBackend::stdout()` instances cannot clobber the live stdout
//!      session's panic state.
//!    - On clean `leave()` (not closed, not discarding), bounded unread bytes
//!      and queued events are saved for a successive in-process stdout session
//!      attached to the same `(st_dev, st_rdev, st_ino)` device, invalidated
//!      automatically if a panic occurs in between.
//!
//! 5. **Hang-up detection and post-panic closure normalisation:**
//!    - `read() == 0` is disambiguated with a zero-timeout `poll()`: `POLLHUP`
//!      (or `POLLERR`/`POLLNVAL`) means closed; otherwise it is treated like
//!      `EAGAIN`.
//!    - `EIO`, `ENXIO`, and `EBADF` on read, reopen, or post-panic re-entry
//!      mark the reader closed and normalise to `io::ErrorKind::UnexpectedEof`.
//!
//! 6. **Bounded processing, expiry, and warnings:**
//!    - Fixed per-turn byte and iteration budgets prevent input floods from
//!      starving rendering or timers.
//!    - `flush_expired` runs only when the terminal was drained to empty, all
//!      bytes were fed, and the parser is not backpressured.
//!    - Recoverable stall warnings ([`parser::InputError`]) stay internal and
//!      are cleared whenever a payload ends, including when a new payload
//!      begins in the same `feed()` call (tracked via `discard_generation`).
//!
//! 7. **Shutdown draining and panic recovery:**
//!    - On normal `leave()`, if neither the parser nor `unread_buf` has an
//!      incomplete payload, `leave()` neither drains nor flushes.
//!    - If a payload is incomplete (in the parser or buffered in `unread_buf`
//!      under backpressure), `leave()` stays in raw mode and drains 1 byte at
//!      a time until the terminator arrives (stopping without flushing or
//!      reading past it) or `SHUTDOWN_DRAIN_LIMIT` (200 ms) elapses (flushing
//!      with `tcflush(TCIFLUSH)`).
//!    - In the panic hook, `drain_stdout_input_on_panic()` reads the live
//!      stdout session's lock-free `AtomicU8` discard state (`DiscardState`),
//!      reopens the terminal without heap allocations or locks, and runs a
//!      bounded 1-byte drain in raw mode. If the terminator arrives within
//!      `SHUTDOWN_DRAIN_LIMIT`, it stops cleanly right at the terminator
//!      without flushing and records `PANIC_DRAINED_CLEANLY` so a caught
//!      panic's `reopen_preserving_parser` exits discarding cleanly. If the
//!      limit elapses first, instead of blindly calling `tcflush(TCIFLUSH)`
//!      (which could destroy an already-queued terminator and lock up a
//!      resumed caught-panic session), it performs a bounded non-blocking
//!      1-byte sweep of already-queued kernel bytes (`PANIC_FINAL_SWEEP_BYTES`)
//!      through `DiscardState::step_byte`, recording exact partial-terminator
//!      progress so a resumed parser (including payloads buffered in
//!      `unread_buf`) stays synchronised as long as the kernel does not drop
//!      the terminator while the terminal is back in canonical mode, without
//!      ever allowing a timeout to turn discarded payloads into keyboard
//!      commands.
//!    - `reopen_preserving_parser` also drains the previous `SIGWINCH` pipe
//!      and preserves pending resize notifications across caught panics.
//!
//!    **Remaining limitations:**
//!    - Bounded draining reduces but cannot eliminate the risk of late payloads
//!      reaching the shell after an uncaught panic when a paste continues
//!      streaming past `SHUTDOWN_DRAIN_LIMIT`, or if the process is killed with
//!      `SIGKILL` or exits without running `leave()` or the panic hook.
//!    - **Caught-panic canonical-mode gap lockup:** After a caught panic, the
//!      panic hook restores the terminal to ordinary canonical (line) mode
//!      until the application's next Bruiser call re-enters raw mode. If more
//!      than ~4 KiB of bracketed paste with no line breaks arrives during that
//!      gap, Linux's `N_TTY` canonical buffer discards the excess bytes
//!      including the end marker (`\x1b[201~`), leaving the resumed parser in
//!      discarding mode (ignoring typing and `Ctrl+C` until another bracketed
//!      paste closes it). With no gap, multi-megabyte pastes recover cleanly.
//!
//! # Future roadmap milestones (not part of Bruiser 0.1.1)
//!
//! - **Caught-panic canonical-mode gap recovery:** Address the remaining
//!   narrow keyboard lockup when >4 KiB of newline-free bracketed paste arrives
//!   while the terminal is in canonical mode between a caught panic and the
//!   application's next Bruiser call.
//! - **Standalone extraction (`brawlertui-jab`):** Jab is kept internally
//!   modular and free of rendering, buffer, or backend dependencies so it can
//!   be extracted into a standalone `brawlertui-jab` crate in a future release
//!   once its internal API settles. That extraction is a roadmap milestone
//!   only and is not part of Bruiser 0.1.1.

#[cfg(target_os = "linux")]
pub(crate) mod linux;
pub(crate) mod parser;
