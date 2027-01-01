//! Incremental, bounded terminal input parser.
//!
//! Turns raw terminal byte streams into Bruiser [`Event`] values with:
//! - no I/O and no `unsafe` code,
//! - bounded memory (fixed sequence buffer and event queue capacity with
//!   explicit backpressure so valid input is never silently discarded),
//! - clean absorption of bracketed paste and unsupported CSI, SS3, OSC, DCS,
//!   and APC sequences so their payloads cannot leak as unintended commands,
//! - separate timeouts for ambiguous `Esc`/`Alt` prefixes ([`ESC_TIMEOUT`])
//!   versus started keys, mouse reports and characters
//!   ([`SEQUENCE_IDLE_TIMEOUT`]),
//! - no timeout that turns a recognised paste or string back into typing: it is
//!   discarded until it really ends, and a long silence is reported as an
//!   [`InputError`] instead ([`DISCARD_STALL_TIMEOUT`]), and
//! - honest mouse decoding (releasing a single tracked button in X10/rxvt mode
//!   without inventing button identity when zero or multiple buttons are held).
//!
//! # Unavoidable legacy terminal protocol ambiguities
//!
//! Legacy terminal input protocols multiplex keyboard input and terminal
//! replies onto a single byte stream, so some byte sequences overlap and cannot
//! be distinguished by a pure parser:
//!
//! - **`Alt+]` (`ESC ]`), `Alt+P` (`ESC P`), and `Alt+_` (`ESC _`):**
//!   These share their 2-byte prefix with OSC, DCS, and APC string introducers.
//!   Jab waits up to [`ESC_TIMEOUT`] for a following byte: if it matches a real
//!   terminal reply start (ASCII digit for OSC; parameter/prefix byte for DCS;
//!   `G` for Kitty graphics APC), Jab absorbs the string; otherwise it emits
//!   `Alt+<key>` and processes the following byte normally. If a user rapidly
//!   types `Alt+]` followed by a digit, `Alt+P` followed by a digit or DCS
//!   prefix, or `Alt+_` followed by `G`, the bytes are indistinguishable from a
//!   terminal reply. Jab then also discards whatever is typed next, until the
//!   string ends (see "How discarding ends" below). `ESC X` and `ESC ^` are
//!   always decoded immediately as `Alt+X` and `Alt+^`, because terminals do not
//!   emit SOS or PM replies as input.
//! - **Replies that stall inside their introducer:**
//!   If more than [`ESC_TIMEOUT`] passes straight after the `ESC`, or after
//!   `ESC ]`, `ESC P` or `ESC _`, the bytes so far are identical to a key press.
//!   Jab reports `Esc` or `Alt+<key>`, and the rest of the reply arrives as
//!   typing. A longer wait would delay every real press of those keys.
//! - **Keys and reports that stall part-way:**
//!   An incomplete CSI, SS3, X10 mouse report or UTF-8 character is dropped
//!   after [`SEQUENCE_IDLE_TIMEOUT`]. If the rest arrives later still, it is read
//!   as typing. This includes a paste whose start marker itself is cut by such a
//!   pause. Waiting forever instead would let a stray `ESC [` (`Alt+[`) swallow
//!   the next key however much later it is pressed.
//! - **Cursor Position Reports vs. modified F3 (`CSI 1 ; <n> R`):**
//!   `CSI 1 ; 1 R` is always discarded as a Cursor Position Report at row 1,
//!   column 1 (unmodified F3 is `ESC O R`, not `CSI 1 ; 1 R`). Any `CSI <r> ;
//!   <c> R` with `r != 1` or `c > 16` is also discarded. However, `CSI 1 ; 2 R`
//!   through `CSI 1 ; 16 R` are byte-identical to both a Cursor Position Report
//!   on row 1 (columns 2..=16) and modified F3 (e.g., `Shift+F3` is `CSI 1 ; 2
//!   R`). Because Bruiser does not request cursor position reports, Jab decodes
//!   `CSI 1 ; 2..=16 R` as modified F3.
//! - **Multi-button X10/rxvt mouse releases:**
//!   X10 (`ESC [ M # x y`) and rxvt (`ESC [ 35 ; x ; y M`) encode button
//!   release without identifying which button was released. When exactly one
//!   button is tracked as held, Jab emits `Release` for that known button. When
//!   zero or multiple buttons are held, the released button cannot be known, so
//!   Jab discards the release (and clears the multi-button mask so future
//!   single-button clicks recover cleanly) rather than guessing.
//! - **Ctrl+C (`0x03`) inside strings and bracketed paste vs. CSI/SS3:**
//!   Inside a short control sequence (`CSI`, `SS3`, or malformed `X10`), C0
//!   control bytes abort the sequence and execute normally (standard VT500
//!   behaviour), so `Ctrl+C` survives a truncated key sequence. Inside an
//!   OSC/DCS/APC string or bracketed paste, a `0x03` in the data is identical to
//!   a pressed `Ctrl+C`, so it is always discarded as data, however long the
//!   string or paste has lasted.
//!
//! # How discarding ends
//!
//! Elapsed time alone never ends a recognised string or paste:
//!
//! - A bracketed paste ends only at `ESC [ 201 ~`.
//! - A string ends at `ST` (`ESC \`), or `BEL` for OSC. As in any VT parser,
//!   `CAN` (`Ctrl+X`), `SUB` (`Ctrl+Z`) or an `ESC` that starts another sequence
//!   also ends it. Terminals do not put those bytes inside a reply.
//! - An oversized CSI ends at its final byte, or at any byte that cannot be part
//!   of one.
//!
//! If the end never comes, key presses are discarded too. Once no byte has
//! arrived for [`DISCARD_STALL_TIMEOUT`], Jab reports one [`InputError`] and
//! *keeps discarding*, so a late remainder still cannot act as commands. While
//! bytes keep arriving there is no error, because a stream that never ends looks
//! the same as a long paste. Only resetting or replacing the [`Parser`]
//! abandons the payload.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

/// How long a lone `0x1B` or ambiguous 2-byte `ESC ]` / `ESC P` / `ESC _`
/// prefix waits for follow-up bytes before resolving as `Esc` or `Alt+<key>`.
pub(crate) const ESC_TIMEOUT: Duration = Duration::from_millis(25);

/// How long an incomplete key, mouse report or character (CSI, SS3, X10 mouse or
/// UTF-8) tolerates an idle gap between bytes before it is dropped.
pub(crate) const SEQUENCE_IDLE_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a string, oversized CSI or bracketed paste may go without a byte
/// before an [`InputError`] is reported. Discarding continues afterwards.
pub(crate) const DISCARD_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum bytes buffered for a single recognised sequence (CSI, SS3, UTF-8).
/// Any longer CSI sequence is unsupported and drained in O(1) memory until its
/// final byte.
pub(crate) const MAX_SEQUENCE_BYTES: usize = 64;

/// Maximum parsed events held in the queue before [`Parser::feed`] applies
/// backpressure and stops consuming input bytes.
pub(crate) const MAX_EVENTS: usize = 256;

const BRACKETED_PASTE_END: &[u8; 6] = b"\x1b[201~";

/// Input stopped arriving inside something the parser is discarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputError {
    /// A bracketed paste has not been closed by `ESC [ 201 ~`.
    UnterminatedPaste,
    /// An OSC, DCS or APC string, or an oversized CSI, has not been closed.
    UnterminatedSequence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StringKind {
    /// OSC (`ESC ]`): terminated by `BEL` (`0x07`) or `ST` (`ESC \`).
    Osc,
    /// DCS (`ESC P`): terminated by `ST` (`ESC \`).
    Dcs,
    /// APC (`ESC _`): terminated by `ST` (`ESC \`).
    Apc,
}

/// Compact, lock-free snapshot of [`Parser`]'s active discarding state.
///
/// Encodes into a single `u8` (`0..=13`) so the panic hook can inspect and
/// advance payload draining without heap allocations, locks, or `unsafe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscardState {
    None,
    DiscardCsi,
    DiscardString { kind: StringKind, esc_seen: bool },
    BracketedPaste { end_matched: u8 },
}

impl DiscardState {
    pub(crate) const fn is_discarding(self) -> bool {
        !matches!(self, Self::None)
    }

    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::DiscardCsi => 1,
            Self::DiscardString {
                kind: StringKind::Osc,
                esc_seen: false,
            } => 2,
            Self::DiscardString {
                kind: StringKind::Osc,
                esc_seen: true,
            } => 3,
            Self::DiscardString {
                kind: StringKind::Dcs,
                esc_seen: false,
            } => 4,
            Self::DiscardString {
                kind: StringKind::Dcs,
                esc_seen: true,
            } => 5,
            Self::DiscardString {
                kind: StringKind::Apc,
                esc_seen: false,
            } => 6,
            Self::DiscardString {
                kind: StringKind::Apc,
                esc_seen: true,
            } => 7,
            Self::BracketedPaste { end_matched } if end_matched < 6 => 8 + end_matched,
            Self::BracketedPaste { .. } => 8,
        }
    }

    pub(crate) const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::DiscardCsi,
            2 => Self::DiscardString {
                kind: StringKind::Osc,
                esc_seen: false,
            },
            3 => Self::DiscardString {
                kind: StringKind::Osc,
                esc_seen: true,
            },
            4 => Self::DiscardString {
                kind: StringKind::Dcs,
                esc_seen: false,
            },
            5 => Self::DiscardString {
                kind: StringKind::Dcs,
                esc_seen: true,
            },
            6 => Self::DiscardString {
                kind: StringKind::Apc,
                esc_seen: false,
            },
            7 => Self::DiscardString {
                kind: StringKind::Apc,
                esc_seen: true,
            },
            8..=13 => Self::BracketedPaste {
                end_matched: raw - 8,
            },
            _ => Self::None,
        }
    }

    /// Advance a discarding state by one byte, mirroring [`Parser`]'s exact
    /// termination rules without allocating or mutating any parser state.
    pub(crate) fn step_byte(self, byte: u8) -> Self {
        match self {
            Self::None => Self::None,
            Self::DiscardCsi => {
                if (0x20..=0x3F).contains(&byte) {
                    Self::DiscardCsi
                } else {
                    Self::None
                }
            }
            Self::DiscardString { kind, esc_seen } => {
                if byte == 0x18 || byte == 0x1A {
                    return Self::None;
                }
                if esc_seen {
                    if byte == 0x1B {
                        Self::DiscardString {
                            kind,
                            esc_seen: true,
                        }
                    } else {
                        // Either `\` (ST) or a fresh escape sequence ends the string.
                        Self::None
                    }
                } else if kind == StringKind::Osc && byte == 0x07 {
                    Self::None
                } else if byte == 0x1B {
                    Self::DiscardString {
                        kind,
                        esc_seen: true,
                    }
                } else {
                    Self::DiscardString {
                        kind,
                        esc_seen: false,
                    }
                }
            }
            Self::BracketedPaste { end_matched } => {
                let mut matched = usize::from(end_matched);
                if matched < BRACKETED_PASTE_END.len() && byte == BRACKETED_PASTE_END[matched] {
                    matched += 1;
                    if matched == BRACKETED_PASTE_END.len() {
                        return Self::None;
                    }
                } else if byte == BRACKETED_PASTE_END[0] {
                    matched = 1;
                } else {
                    matched = 0;
                }
                Self::BracketedPaste {
                    end_matched: matched as u8,
                }
            }
        }
    }
}

#[derive(Debug)]
enum State {
    Ground,
    /// Received `0x1B`, waiting to see whether it is bare `Esc`, `Alt+<key>`,
    /// or a multi-byte escape sequence.
    Esc {
        deadline: Instant,
    },
    /// Received `ESC ]`, `ESC P`, or `ESC _`, waiting up to [`ESC_TIMEOUT`] for
    /// one lookahead byte to distinguish a terminal reply from `Alt+<key>`.
    MaybeString {
        kind: StringKind,
        introducer: u8,
        deadline: Instant,
    },
    /// Received `ESC O`, waiting for the SS3 final byte.
    Ss3 {
        deadline: Instant,
    },
    /// Received `ESC [` and accumulating parameter/intermediate bytes up to
    /// [`MAX_SEQUENCE_BYTES`].
    Csi {
        buf: Vec<u8>,
        deadline: Instant,
    },
    /// Received `ESC [ M`, waiting for the 3 X10 mouse bytes (`cb`, `cx`, `cy`).
    X10Mouse {
        buf: [u8; 3],
        len: usize,
        deadline: Instant,
    },
    /// Draining an unsupported or oversized CSI sequence in O(1) memory until
    /// its final byte (`0x40..=0x7E`) or a control byte.
    DiscardCsi {
        /// When to report a stall; `None` once this one has been reported.
        stall_deadline: Option<Instant>,
    },
    /// Draining an unsupported string sequence (OSC/DCS/APC) in O(1) memory
    /// until its terminator (`ST`, or `BEL` for OSC) or a cancelling byte.
    DiscardString {
        kind: StringKind,
        esc_seen: bool,
        /// When to report a stall; `None` once this one has been reported.
        stall_deadline: Option<Instant>,
    },
    /// Discarding bracketed paste payload (`ESC [ 200 ~` .. `ESC [ 201 ~`) in
    /// O(1) memory until the end marker.
    BracketedPaste {
        end_matched: usize,
        /// When to report a stall; `None` once this one has been reported.
        stall_deadline: Option<Instant>,
    },
    /// Accumulating a multibyte UTF-8 scalar (plain or `Alt`-prefixed).
    Utf8 {
        buf: [u8; 4],
        len: usize,
        expected: usize,
        alt: bool,
        deadline: Instant,
    },
}

/// Pure, incremental parser for terminal input bytes.
pub(crate) struct Parser {
    state: State,
    events: VecDeque<Event>,
    /// Set when [`Parser::feed`] stops early due to queue backpressure while
    /// the caller still has unread bytes from the same buffer. While set,
    /// [`Parser::flush_expired`] will not split a pending sequence.
    backpressured: bool,
    /// Bitmask of currently held mouse buttons (bit 0 = Left, 1 = Middle,
    /// 2 = Right) for honest X10/rxvt release attribution.
    held_buttons: u8,
    /// Set by [`Parser::flush_expired`] when discarded input stalls.
    error: Option<InputError>,
    /// Monotonically incremented whenever the parser enters a new discarding
    /// payload (`BracketedPaste`, `DiscardString`, or `DiscardCsi`), so callers
    /// can tell when a new payload replaced an earlier stalled one within a
    /// single [`Parser::feed`] call.
    discard_generation: u64,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Ground,
            events: VecDeque::with_capacity(32),
            backpressured: false,
            held_buttons: 0,
            error: None,
            discard_generation: 0,
        }
    }

    /// Maximum number of events that consuming one byte from the current state
    /// can enqueue.
    fn max_events_for_next_byte(&self) -> usize {
        match self.state {
            State::MaybeString { .. } => 2,
            _ => 1,
        }
    }

    /// Feed bytes read from the terminal at timestamp `now`.
    ///
    /// Returns the number of bytes consumed from `bytes`. When the internal
    /// event queue does not have room for the next byte's worst-case output
    /// within [`MAX_EVENTS`], consumption stops cleanly so the caller can drain
    /// events via [`Parser::pop`] and feed the remaining tail without losing
    /// valid input or splitting an in-progress escape sequence.
    pub(crate) fn feed(&mut self, bytes: &[u8], now: Instant) -> usize {
        let mut consumed = 0;
        while consumed < bytes.len() {
            if self.events.len() + self.max_events_for_next_byte() > MAX_EVENTS {
                self.backpressured = true;
                return consumed;
            }
            let byte = bytes[consumed];
            consumed += 1;
            self.step(byte, now);
        }
        self.backpressured = false;
        consumed
    }

    /// Resolve a pending bare `Esc` or `Alt+<introducer>`, drop an expired
    /// incomplete sequence, or report that discarded input has stalled.
    ///
    /// Call this only when the terminal has no more bytes to read. Otherwise a
    /// slow application, not a pause in the input, could expire a sequence.
    ///
    /// Does nothing while the parser is paused mid-buffer due to queue
    /// backpressure (`feed` returned fewer bytes than supplied), so slow
    /// application draining cannot split an already-read sequence.
    pub(crate) fn flush_expired(&mut self, now: Instant) {
        if self.backpressured {
            return;
        }
        let Some(deadline) = self.state_deadline() else {
            return;
        };
        if now < deadline {
            return;
        }
        match &mut self.state {
            State::Esc { .. } => {
                if self.events.len() < MAX_EVENTS {
                    self.events
                        .push_back(Event::Key(KeyEvent::new(KeyCode::Esc)));
                    self.state = State::Ground;
                }
            }
            State::MaybeString { introducer, .. } => {
                let introducer = *introducer;
                if self.events.len() < MAX_EVENTS {
                    if let Some(mut key) = decode_single_byte(introducer) {
                        key.modifiers.alt = true;
                        self.events.push_back(Event::Key(key));
                    }
                    self.state = State::Ground;
                }
            }
            // Stay in the discarding state: what arrives later is still payload.
            State::BracketedPaste { stall_deadline, .. } => {
                *stall_deadline = None;
                self.error = Some(InputError::UnterminatedPaste);
            }
            State::DiscardString { stall_deadline, .. } | State::DiscardCsi { stall_deadline } => {
                *stall_deadline = None;
                self.error = Some(InputError::UnterminatedSequence);
            }
            State::Ground
            | State::Ss3 { .. }
            | State::Csi { .. }
            | State::X10Mouse { .. }
            | State::Utf8 { .. } => self.state = State::Ground,
        }
    }

    fn state_deadline(&self) -> Option<Instant> {
        match &self.state {
            State::Ground => None,
            State::Esc { deadline }
            | State::MaybeString { deadline, .. }
            | State::Ss3 { deadline }
            | State::Csi { deadline, .. }
            | State::X10Mouse { deadline, .. }
            | State::Utf8 { deadline, .. } => Some(*deadline),
            State::DiscardCsi { stall_deadline }
            | State::DiscardString { stall_deadline, .. }
            | State::BracketedPaste { stall_deadline, .. } => *stall_deadline,
        }
    }

    /// Earliest instant at which [`Parser::flush_expired`] has work, if any.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if self.backpressured {
            return None;
        }
        self.state_deadline()
    }

    /// Remove and return the next parsed event.
    pub(crate) fn pop(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Remove and return a reported input error.
    ///
    /// Queued events came first, so drain them with [`Parser::pop`] before this.
    pub(crate) fn take_error(&mut self) -> Option<InputError> {
        self.error.take()
    }

    pub(crate) fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn queued_events(&self) -> usize {
        self.events.len()
    }

    pub(crate) fn has_capacity(&self) -> bool {
        self.events.len() + self.max_events_for_next_byte() <= MAX_EVENTS
    }

    /// True while the parser is actively discarding a recognised bracketed
    /// paste, OSC/DCS/APC string, or oversized CSI sequence.
    pub(crate) fn is_discarding(&self) -> bool {
        self.discard_state().is_discarding()
    }

    /// Snapshot of the active discarding state for lock-free panic coordination.
    pub(crate) fn discard_state(&self) -> DiscardState {
        match self.state {
            State::DiscardCsi { .. } => DiscardState::DiscardCsi,
            State::DiscardString { kind, esc_seen, .. } => {
                DiscardState::DiscardString { kind, esc_seen }
            }
            State::BracketedPaste { end_matched, .. } => DiscardState::BracketedPaste {
                end_matched: end_matched.min(5) as u8,
            },
            _ => DiscardState::None,
        }
    }

    /// Generation counter incremented whenever a new discarded payload begins.
    pub(crate) fn discard_generation(&self) -> u64 {
        self.discard_generation
    }

    /// Synchronise this parser's discarding state with progress made by the
    /// panic hook while the process was unwinding a caught panic.
    pub(crate) fn sync_discard_state_from_panic(&mut self, state: DiscardState, now: Instant) {
        match state {
            DiscardState::None => {
                if self.is_discarding() {
                    self.state = State::Ground;
                    self.error = None;
                }
            }
            DiscardState::DiscardCsi => {
                if matches!(self.state, State::DiscardCsi { .. }) {
                    self.state = State::DiscardCsi {
                        stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                    };
                }
            }
            DiscardState::DiscardString { kind, esc_seen } => {
                if matches!(self.state, State::DiscardString { .. }) {
                    self.state = State::DiscardString {
                        kind,
                        esc_seen,
                        stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                    };
                }
            }
            DiscardState::BracketedPaste { end_matched } => {
                if matches!(self.state, State::BracketedPaste { .. }) {
                    self.state = State::BracketedPaste {
                        end_matched: usize::from(end_matched.min(5)),
                        stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                    };
                }
            }
        }
    }

    /// Clear an incomplete non-discarding escape introducer (`Esc`, `Csi`,
    /// `MaybeString`) when the panic hook already drained a payload whose
    /// introducer spanned the parser and unread buffer.
    pub(crate) fn clear_incomplete_introducer(&mut self) {
        if matches!(
            self.state,
            State::Esc { .. } | State::Csi { .. } | State::MaybeString { .. }
        ) {
            self.state = State::Ground;
        }
    }

    /// Drain all queued events out of the parser (for in-process session carryover).
    pub(crate) fn take_queued_events(&mut self) -> VecDeque<Event> {
        std::mem::take(&mut self.events)
    }

    /// Restore previously carried-over events into a fresh parser.
    pub(crate) fn restore_queued_events(&mut self, events: VecDeque<Event>) {
        self.events = events;
    }

    /// Non-destructively simulate how `unread` bytes advance the parser's
    /// discarding state.
    ///
    /// Returns `(final_discard_state, payload_start_offset)` where
    /// `payload_start_offset` is `Some(idx)` when an unfinished payload started
    /// at (or before, for `idx == 0`) byte `idx` of `unread`. Stack-only and
    /// allocation-free.
    pub(crate) fn probe_unread_discard_state(
        &self,
        unread: &[u8],
    ) -> (DiscardState, Option<usize>) {
        #[derive(Clone, Copy)]
        enum Probe {
            Ground,
            Esc {
                start: usize,
            },
            MaybeString {
                kind: StringKind,
                start: usize,
            },
            Ss3,
            Csi {
                buf: [u8; MAX_SEQUENCE_BYTES],
                len: usize,
                start: usize,
            },
            X10Mouse {
                len: usize,
            },
            Utf8 {
                len: usize,
                expected: usize,
            },
            Discarding {
                state: DiscardState,
                start: Option<usize>,
            },
        }

        let mut probe = match &self.state {
            State::Ground => Probe::Ground,
            State::Esc { .. } => Probe::Esc { start: 0 },
            State::MaybeString { kind, .. } => Probe::MaybeString {
                kind: *kind,
                start: 0,
            },
            State::Ss3 { .. } => Probe::Ss3,
            State::Csi { buf, .. } => {
                let mut stack = [0u8; MAX_SEQUENCE_BYTES];
                let len = buf.len().min(MAX_SEQUENCE_BYTES);
                stack[..len].copy_from_slice(&buf[..len]);
                Probe::Csi {
                    buf: stack,
                    len,
                    start: 0,
                }
            }
            State::X10Mouse { len, .. } => Probe::X10Mouse { len: *len },
            State::Utf8 { len, expected, .. } => Probe::Utf8 {
                len: *len,
                expected: *expected,
            },
            State::DiscardCsi { .. }
            | State::DiscardString { .. }
            | State::BracketedPaste { .. } => Probe::Discarding {
                state: self.discard_state(),
                start: None,
            },
        };

        let step_ground = |byte: u8, idx: usize| -> Probe {
            if byte == 0x1B {
                Probe::Esc { start: idx }
            } else if decode_single_byte(byte).is_some() {
                Probe::Ground
            } else if let Some(expected) = utf8_expected_len(byte) {
                Probe::Utf8 { len: 1, expected }
            } else {
                Probe::Ground
            }
        };

        let step_esc = |byte: u8, start: usize, idx: usize| -> Probe {
            match byte {
                b'[' => Probe::Csi {
                    buf: [0u8; MAX_SEQUENCE_BYTES],
                    len: 0,
                    start,
                },
                b'O' => Probe::Ss3,
                b']' => Probe::MaybeString {
                    kind: StringKind::Osc,
                    start,
                },
                b'P' => Probe::MaybeString {
                    kind: StringKind::Dcs,
                    start,
                },
                b'_' => Probe::MaybeString {
                    kind: StringKind::Apc,
                    start,
                },
                0x1B => Probe::Esc { start: idx },
                other => {
                    if let Some(expected) = utf8_expected_len(other) {
                        Probe::Utf8 { len: 1, expected }
                    } else {
                        Probe::Ground
                    }
                }
            }
        };

        for (idx, &byte) in unread.iter().enumerate() {
            probe = match probe {
                Probe::Ground => step_ground(byte, idx),
                Probe::Esc { start } => step_esc(byte, start, idx),
                Probe::MaybeString { kind, start } => {
                    if looks_like_string_reply_start(kind, byte) {
                        Probe::Discarding {
                            state: DiscardState::DiscardString {
                                kind,
                                esc_seen: false,
                            },
                            start: Some(start),
                        }
                    } else {
                        step_ground(byte, idx)
                    }
                }
                Probe::Ss3 => {
                    if byte == 0x1B {
                        Probe::Esc { start: idx }
                    } else {
                        Probe::Ground
                    }
                }
                Probe::Csi {
                    mut buf,
                    len,
                    start,
                } => {
                    if byte == 0x1B {
                        Probe::Esc { start: idx }
                    } else if byte == 0x18 || byte == 0x1A || byte < 0x20 {
                        Probe::Ground
                    } else if len == 0 && byte == b'M' {
                        Probe::X10Mouse { len: 0 }
                    } else if len == 0 && byte == b'[' {
                        buf[0] = byte;
                        Probe::Csi { buf, len: 1, start }
                    } else if len == 1 && buf[0] == b'[' {
                        Probe::Ground
                    } else if (0x20..=0x3F).contains(&byte) {
                        if len < MAX_SEQUENCE_BYTES {
                            buf[len] = byte;
                            Probe::Csi {
                                buf,
                                len: len + 1,
                                start,
                            }
                        } else {
                            Probe::Discarding {
                                state: DiscardState::DiscardCsi,
                                start: Some(start),
                            }
                        }
                    } else if (0x40..=0x7E).contains(&byte) {
                        if byte == b'~' && len == 3 && &buf[..3] == b"200" {
                            Probe::Discarding {
                                state: DiscardState::BracketedPaste { end_matched: 0 },
                                start: Some(start),
                            }
                        } else {
                            Probe::Ground
                        }
                    } else {
                        Probe::Ground
                    }
                }
                Probe::X10Mouse { len } => {
                    if byte == 0x1B {
                        Probe::Esc { start: idx }
                    } else if byte == 0x18 || byte == 0x1A || byte < 0x20 || len + 1 >= 3 {
                        Probe::Ground
                    } else {
                        Probe::X10Mouse { len: len + 1 }
                    }
                }
                Probe::Utf8 { len, expected } => {
                    if (byte & 0xC0) == 0x80 {
                        if len + 1 >= expected {
                            Probe::Ground
                        } else {
                            Probe::Utf8 {
                                len: len + 1,
                                expected,
                            }
                        }
                    } else {
                        step_ground(byte, idx)
                    }
                }
                Probe::Discarding { state, start } => match state {
                    DiscardState::DiscardCsi if byte == 0x1B => Probe::Esc { start: idx },
                    DiscardState::DiscardString { esc_seen: true, .. }
                        if byte != b'\\' && byte != 0x1B && byte != 0x18 && byte != 0x1A =>
                    {
                        step_esc(byte, idx.saturating_sub(1), idx)
                    }
                    other => {
                        let next = other.step_byte(byte);
                        if next.is_discarding() {
                            Probe::Discarding { state: next, start }
                        } else {
                            Probe::Ground
                        }
                    }
                },
            };
        }

        match probe {
            Probe::Discarding { state, start } => (state, start),
            _ => (DiscardState::None, None),
        }
    }

    /// Current number of buffered bytes in the active incomplete sequence.
    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        match &self.state {
            State::Ground
            | State::DiscardCsi { .. }
            | State::DiscardString { .. }
            | State::BracketedPaste { .. } => 0,
            State::Esc { .. } => 1,
            State::MaybeString { .. } | State::Ss3 { .. } => 2,
            State::Csi { buf, .. } => buf.len() + 2,
            State::X10Mouse { len, .. } => *len + 3,
            State::Utf8 { len, alt, .. } => *len + usize::from(*alt),
        }
    }

    /// Clear any incomplete sequence, tracked mouse buttons, queued events and
    /// unread error. This abandons a paste or string that is being discarded, so
    /// any later part of it would be read as typing.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn reset(&mut self) {
        self.state = State::Ground;
        self.events.clear();
        self.backpressured = false;
        self.held_buttons = 0;
        self.error = None;
    }

    fn push_event(&mut self, event: Event) {
        debug_assert!(self.events.len() < MAX_EVENTS);
        if let Event::Mouse(mouse) = &event {
            match mouse.kind {
                MouseEventKind::Press(btn) => self.held_buttons |= button_bit(btn),
                MouseEventKind::Release(btn) => self.held_buttons &= !button_bit(btn),
                _ => {}
            }
        }
        self.events.push_back(event);
    }

    fn step(&mut self, byte: u8, now: Instant) {
        let state = std::mem::replace(&mut self.state, State::Ground);
        match state {
            State::Ground => self.step_ground(byte, false, now),
            State::Esc { .. } => self.step_esc(byte, now),
            State::MaybeString {
                kind, introducer, ..
            } => self.step_maybe_string(kind, introducer, byte, now),
            State::Ss3 { .. } => self.step_ss3(byte, now),
            State::Csi { buf, .. } => self.step_csi(buf, byte, now),
            State::X10Mouse { buf, len, .. } => self.step_x10_mouse(buf, len, byte, now),
            State::DiscardCsi { .. } => self.step_discard_csi(byte, now),
            State::DiscardString { kind, esc_seen, .. } => {
                self.step_discard_string(kind, esc_seen, byte, now);
            }
            State::BracketedPaste { end_matched, .. } => {
                self.step_bracketed_paste(end_matched, byte, now);
            }
            State::Utf8 {
                buf,
                len,
                expected,
                alt,
                ..
            } => self.step_utf8(buf, len, expected, alt, byte, now),
        }
    }

    fn step_ground(&mut self, byte: u8, alt: bool, now: Instant) {
        if byte == 0x1B && !alt {
            self.state = State::Esc {
                deadline: now + ESC_TIMEOUT,
            };
            return;
        }
        if let Some(mut key) = decode_single_byte(byte) {
            if alt {
                key.modifiers.alt = true;
            }
            self.push_event(Event::Key(key));
            return;
        }
        if let Some(expected) = utf8_expected_len(byte) {
            let mut buf = [0u8; 4];
            buf[0] = byte;
            self.state = State::Utf8 {
                buf,
                len: 1,
                expected,
                alt,
                deadline: now + SEQUENCE_IDLE_TIMEOUT,
            };
        }
        // Invalid UTF-8 lead or continuation byte (0x80..=0xC1, 0xF5..=0xFF):
        // drop cleanly and stay in Ground.
    }

    fn step_esc(&mut self, byte: u8, now: Instant) {
        match byte {
            b'[' => {
                self.state = State::Csi {
                    buf: Vec::with_capacity(16),
                    deadline: now + SEQUENCE_IDLE_TIMEOUT,
                };
            }
            b'O' => {
                self.state = State::Ss3 {
                    deadline: now + SEQUENCE_IDLE_TIMEOUT,
                };
            }
            b']' => {
                self.state = State::MaybeString {
                    kind: StringKind::Osc,
                    introducer: byte,
                    deadline: now + ESC_TIMEOUT,
                };
            }
            b'P' => {
                self.state = State::MaybeString {
                    kind: StringKind::Dcs,
                    introducer: byte,
                    deadline: now + ESC_TIMEOUT,
                };
            }
            b'_' => {
                self.state = State::MaybeString {
                    kind: StringKind::Apc,
                    introducer: byte,
                    deadline: now + ESC_TIMEOUT,
                };
            }
            0x1B => {
                // Emit the first Esc and keep the second Esc pending so a
                // rapid `Esc` followed by a CSI sequence (`ESC ESC [ A`) works.
                self.push_event(Event::Key(KeyEvent::new(KeyCode::Esc)));
                self.state = State::Esc {
                    deadline: now + ESC_TIMEOUT,
                };
            }
            other => {
                // Alt + key (ASCII including space/punctuation, X, ^, control
                // byte, or UTF-8 lead byte).
                self.step_ground(other, true, now);
            }
        }
    }

    fn step_maybe_string(&mut self, kind: StringKind, introducer: u8, byte: u8, now: Instant) {
        if looks_like_string_reply_start(kind, byte) {
            self.discard_generation = self.discard_generation.wrapping_add(1);
            self.state = State::DiscardString {
                kind,
                esc_seen: false,
                stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
            };
            return;
        }
        // Does not fit a real terminal reply: emit Alt+<introducer> and
        // process `byte` from Ground.
        if let Some(mut key) = decode_single_byte(introducer) {
            key.modifiers.alt = true;
            self.push_event(Event::Key(key));
        }
        self.step_ground(byte, false, now);
    }

    fn step_ss3(&mut self, byte: u8, now: Instant) {
        if byte == 0x1B {
            // Aborted SS3 followed immediately by a new escape sequence.
            self.state = State::Esc {
                deadline: now + ESC_TIMEOUT,
            };
            return;
        }
        if byte == 0x18 || byte == 0x1A {
            // CAN / SUB cancel an in-progress control sequence.
            return;
        }
        if byte < 0x20 {
            // C0 control byte aborts SS3 and executes normally (VT500).
            self.step_ground(byte, false, now);
            return;
        }
        if let Some(code) = decode_ss3_final(byte) {
            self.push_event(Event::Key(KeyEvent::new(code)));
        }
        // Unknown SS3 final byte: discard cleanly so nothing leaks.
    }

    fn step_csi(&mut self, mut buf: Vec<u8>, byte: u8, now: Instant) {
        if byte == 0x1B {
            // Aborted CSI followed by a new escape sequence.
            self.state = State::Esc {
                deadline: now + ESC_TIMEOUT,
            };
            return;
        }
        if byte == 0x18 || byte == 0x1A {
            // CAN / SUB cancel an in-progress control sequence.
            return;
        }
        if byte < 0x20 {
            // C0 control byte aborts CSI and executes normally (VT500).
            self.step_ground(byte, false, now);
            return;
        }
        // X10 / Normal mouse: `ESC [ M` followed by 3 raw coordinate bytes.
        if buf.is_empty() && byte == b'M' {
            self.state = State::X10Mouse {
                buf: [0u8; 3],
                len: 0,
                deadline: now + SEQUENCE_IDLE_TIMEOUT,
            };
            return;
        }
        // Linux console F1-F5: `ESC [ [ A` .. `ESC [ [ E`.
        if buf.is_empty() && byte == b'[' {
            buf.push(byte);
            self.state = State::Csi {
                buf,
                deadline: now + SEQUENCE_IDLE_TIMEOUT,
            };
            return;
        }
        if buf.len() == 1 && buf[0] == b'[' {
            if let b'A'..=b'E' = byte {
                self.push_event(Event::Key(KeyEvent::new(KeyCode::F(1 + byte - b'A'))));
            }
            return;
        }

        // Standard CSI parameter (0x30..=0x3F) and intermediate (0x20..=0x2F) bytes.
        if (0x20..=0x3F).contains(&byte) {
            if buf.len() < MAX_SEQUENCE_BYTES {
                buf.push(byte);
                self.state = State::Csi {
                    buf,
                    deadline: now + SEQUENCE_IDLE_TIMEOUT,
                };
            } else {
                // Sequence exceeds the bounded buffer: drain until final byte
                // in O(1) memory so no payload leaks as key presses.
                self.discard_generation = self.discard_generation.wrapping_add(1);
                self.state = State::DiscardCsi {
                    stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                };
            }
            return;
        }

        // CSI final byte (0x40..=0x7E).
        if (0x40..=0x7E).contains(&byte) {
            if byte == b'~' && buf.as_slice() == b"200" {
                self.discard_generation = self.discard_generation.wrapping_add(1);
                self.state = State::BracketedPaste {
                    end_matched: 0,
                    stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                };
                return;
            }
            if let Some(event) = self.decode_csi(&buf, byte) {
                self.push_event(event);
            }
        }
        // Unexpected non-ASCII byte inside CSI: abort cleanly.
    }

    fn step_x10_mouse(&mut self, mut buf: [u8; 3], mut len: usize, byte: u8, now: Instant) {
        if byte == 0x1B {
            // Short X10 report interrupted by a new escape sequence.
            self.state = State::Esc {
                deadline: now + ESC_TIMEOUT,
            };
            return;
        }
        if byte == 0x18 || byte == 0x1A {
            return;
        }
        if byte < 0x20 {
            // Valid X10 mouse bytes are >= 0x20; C0 control aborts and executes.
            self.step_ground(byte, false, now);
            return;
        }
        buf[len] = byte;
        len += 1;
        if len < 3 {
            self.state = State::X10Mouse {
                buf,
                len,
                deadline: now + SEQUENCE_IDLE_TIMEOUT,
            };
            return;
        }
        if let Some(mouse) = self.decode_x10_mouse(buf) {
            self.push_event(Event::Mouse(mouse));
        }
    }

    fn step_discard_csi(&mut self, byte: u8, now: Instant) {
        if byte == 0x1B {
            self.state = State::Esc {
                deadline: now + ESC_TIMEOUT,
            };
            return;
        }
        if byte == 0x18 || byte == 0x1A || (0x40..=0x7E).contains(&byte) {
            // Cancelled or reached the final byte: back to Ground.
            return;
        }
        if byte < 0x20 {
            self.step_ground(byte, false, now);
            return;
        }
        if (0x20..=0x3F).contains(&byte) {
            self.state = State::DiscardCsi {
                stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
            };
        }
    }

    fn step_discard_string(&mut self, kind: StringKind, esc_seen: bool, byte: u8, now: Instant) {
        if byte == 0x18 || byte == 0x1A {
            // CAN / SUB abort string sequences.
            return;
        }
        if esc_seen {
            if byte == b'\\' {
                // ST (`ESC \`) cleanly terminates the string sequence.
                return;
            }
            // A fresh `ESC` inside a malformed string restarts escape parsing
            // unless it is another `ESC` waiting for `\`.
            if byte == 0x1B {
                self.state = State::DiscardString {
                    kind,
                    esc_seen: true,
                    stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
                };
            } else {
                self.step_esc(byte, now);
            }
            return;
        }
        if kind == StringKind::Osc && byte == 0x07 {
            // BEL terminates OSC.
            return;
        }
        if byte == 0x1B {
            self.state = State::DiscardString {
                kind,
                esc_seen: true,
                stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
            };
        } else {
            self.state = State::DiscardString {
                kind,
                esc_seen: false,
                stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
            };
        }
    }

    fn step_bracketed_paste(&mut self, mut end_matched: usize, byte: u8, now: Instant) {
        if byte == BRACKETED_PASTE_END[end_matched] {
            end_matched += 1;
            if end_matched == BRACKETED_PASTE_END.len() {
                // Reached `ESC [ 201 ~`: back to Ground.
                return;
            }
        } else if byte == BRACKETED_PASTE_END[0] {
            end_matched = 1;
        } else {
            end_matched = 0;
        }
        self.state = State::BracketedPaste {
            end_matched,
            stall_deadline: Some(now + DISCARD_STALL_TIMEOUT),
        };
    }

    fn step_utf8(
        &mut self,
        mut buf: [u8; 4],
        mut len: usize,
        expected: usize,
        alt: bool,
        byte: u8,
        now: Instant,
    ) {
        // Valid UTF-8 continuation byte is 0x80..=0xBF.
        if (byte & 0xC0) != 0x80 {
            // Truncated UTF-8 sequence: drop it and process `byte` from Ground
            // so the next valid key/escape is not lost.
            self.step_ground(byte, false, now);
            return;
        }
        buf[len] = byte;
        len += 1;
        if len < expected {
            self.state = State::Utf8 {
                buf,
                len,
                expected,
                alt,
                deadline: now + SEQUENCE_IDLE_TIMEOUT,
            };
            return;
        }
        if let Some(ch) = std::str::from_utf8(&buf[..len])
            .ok()
            .and_then(|text| text.chars().next())
        {
            let mut key = char_to_key_event(ch);
            if alt {
                key.modifiers.alt = true;
            }
            self.push_event(Event::Key(key));
        }
        // Overlong encodings or UTF-16 surrogates fail `from_utf8` and drop cleanly.
    }

    fn decode_csi(&mut self, params: &[u8], final_byte: u8) -> Option<Event> {
        // SGR mouse: `ESC [ < Pb ; Px ; Py M` or `m`.
        if let Some(rest) = params.strip_prefix(b"<") {
            if final_byte == b'M' || final_byte == b'm' {
                return decode_sgr_mouse(rest, final_byte == b'm').map(Event::Mouse);
            }
            return None;
        }

        // Any other private/prefix CSI (`?`, `>`, `=`, etc.) is unsupported by
        // Bruiser's public Event enum (e.g. DA1, Kitty flags, DECRPM) -> discard.
        if params
            .first()
            .is_some_and(|b| !b.is_ascii_digit() && *b != b';')
        {
            return None;
        }

        // Bare CSI with no parameters.
        if params.is_empty() {
            return match final_byte {
                b'A' => Some(Event::Key(KeyEvent::new(KeyCode::Up))),
                b'B' => Some(Event::Key(KeyEvent::new(KeyCode::Down))),
                b'C' => Some(Event::Key(KeyEvent::new(KeyCode::Right))),
                b'D' => Some(Event::Key(KeyEvent::new(KeyCode::Left))),
                b'H' => Some(Event::Key(KeyEvent::new(KeyCode::Home))),
                b'F' => Some(Event::Key(KeyEvent::new(KeyCode::End))),
                b'Z' => Some(Event::Key(KeyEvent {
                    code: KeyCode::BackTab,
                    modifiers: KeyModifiers {
                        shift: true,
                        ctrl: false,
                        alt: false,
                    },
                })),
                b'P' => Some(Event::Key(KeyEvent::new(KeyCode::F(1)))),
                b'Q' => Some(Event::Key(KeyEvent::new(KeyCode::F(2)))),
                b'S' => Some(Event::Key(KeyEvent::new(KeyCode::F(4)))),
                // FocusGained (`I`), FocusLost (`O`), and other unknown CSI finals
                // are not reported by Bruiser -> discard.
                _ => None,
            };
        }

        let text = std::str::from_utf8(params).ok()?;
        match final_byte {
            b'~' => decode_csi_tilde(text).map(Event::Key),
            b'u' => decode_csi_u(text).map(Event::Key),
            b'M' => self.decode_rxvt_mouse(text).map(Event::Mouse),
            b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'P' | b'Q' | b'R' | b'S' => {
                decode_csi_modified_key(text, final_byte).map(Event::Key)
            }
            _ => None,
        }
    }

    fn decode_x10_mouse(&mut self, buf: [u8; 3]) -> Option<MouseEvent> {
        let cb = buf[0].checked_sub(32)?;
        let cx = u16::from(buf[1].checked_sub(32)?).checked_sub(1)?;
        let cy = u16::from(buf[2].checked_sub(32)?).checked_sub(1)?;
        let (kind, modifiers) = self.decode_legacy_mouse_cb(cb)?;
        Some(MouseEvent {
            kind,
            x: cx,
            y: cy,
            modifiers,
        })
    }

    fn decode_rxvt_mouse(&mut self, text: &str) -> Option<MouseEvent> {
        let mut parts = text.split(';');
        let cb = parts.next()?.parse::<u8>().ok()?.checked_sub(32)?;
        let cx = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        let cy = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        if parts.next().is_some() {
            return None;
        }
        let (kind, modifiers) = self.decode_legacy_mouse_cb(cb)?;
        Some(MouseEvent {
            kind,
            x: cx,
            y: cy,
            modifiers,
        })
    }

    fn decode_legacy_mouse_cb(&mut self, cb: u8) -> Option<(MouseEventKind, KeyModifiers)> {
        let button_number = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
        let motion = (cb & 0b0010_0000) != 0;
        if button_number == 3 && !motion {
            let modifiers = mouse_cb_modifiers(cb);
            return match self.held_buttons.count_ones() {
                1 => {
                    let btn = single_button_from_mask(self.held_buttons)?;
                    Some((MouseEventKind::Release(btn), modifiers))
                }
                0 => None,
                _ => {
                    // Unavoidable X10/rxvt protocol ambiguity when multiple
                    // buttons are held: discard without guessing and clear the
                    // mask so future single-button clicks recover cleanly.
                    self.held_buttons = 0;
                    None
                }
            };
        }
        decode_mouse_cb(cb, false)
    }
}

fn looks_like_string_reply_start(kind: StringKind, byte: u8) -> bool {
    match kind {
        // Real OSC replies start with a numeric parameter (e.g. 0, 4, 10, 11, 52).
        StringKind::Osc => byte.is_ascii_digit(),
        // Real DCS replies (DECRQSS, XTGETTCAP, XTVERSION, DA3, etc.) start
        // with a parameter or status/prefix byte, not ordinary typing or ESC.
        StringKind::Dcs => matches!(
            byte,
            b'0'..=b'9' | b'+' | b'=' | b'!' | b'$' | b'>' | b'<' | b'?' | b';' | b':'
        ),
        // Kitty graphics APC replies start with `G` (`ESC _ G ...`).
        StringKind::Apc => byte == b'G',
    }
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0b001,
        MouseButton::Middle => 0b010,
        MouseButton::Right => 0b100,
    }
}

fn single_button_from_mask(mask: u8) -> Option<MouseButton> {
    match mask {
        0b001 => Some(MouseButton::Left),
        0b010 => Some(MouseButton::Middle),
        0b100 => Some(MouseButton::Right),
        _ => None,
    }
}

fn utf8_expected_len(lead: u8) -> Option<usize> {
    match lead {
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

fn char_to_key_event(ch: char) -> KeyEvent {
    KeyEvent {
        code: KeyCode::Char(ch),
        modifiers: KeyModifiers {
            shift: ch.is_uppercase(),
            ctrl: false,
            alt: false,
        },
    }
}

/// Decode a single non-escape ASCII byte in raw mode, matching Bruiser's
/// existing Crossterm keyboard mapping.
fn decode_single_byte(byte: u8) -> Option<KeyEvent> {
    let key = match byte {
        b'\r' => KeyEvent::new(KeyCode::Enter),
        b'\t' => KeyEvent::new(KeyCode::Tab),
        0x7F => KeyEvent::new(KeyCode::Backspace),
        0x00 => KeyEvent {
            code: KeyCode::Char(' '),
            modifiers: KeyModifiers::ctrl(),
        },
        c @ 0x01..=0x1A => KeyEvent {
            code: KeyCode::Char((c - 0x01 + b'a') as char),
            modifiers: KeyModifiers::ctrl(),
        },
        c @ 0x1C..=0x1F => KeyEvent {
            code: KeyCode::Char((c - 0x1C + b'4') as char),
            modifiers: KeyModifiers::ctrl(),
        },
        0x20..=0x7E => char_to_key_event(byte as char),
        _ => return None,
    };
    Some(key)
}

fn decode_ss3_final(byte: u8) -> Option<KeyCode> {
    Some(match byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        val @ b'P'..=b'S' => KeyCode::F(1 + val - b'P'),
        _ => return None,
    })
}

fn decode_csi_u(text: &str) -> Option<KeyEvent> {
    let mut parts = text.split(';');
    let code_part = parts.next()?;
    let cp_str = code_part.split(':').next()?;
    let codepoint: u32 = cp_str.parse().ok()?;
    let modifiers = match parts.next() {
        Some(mod_part) if !mod_part.is_empty() => {
            let (_, mods, is_release) = parse_modifier_param(mod_part)?;
            if is_release {
                return None;
            }
            mods
        }
        _ => KeyModifiers::NONE,
    };
    // Optional third parameter is associated text; reject more than 3 parts.
    if parts.nth(1).is_some() {
        return None;
    }

    let (code, mut modifiers) = match codepoint {
        27 => (KeyCode::Esc, modifiers),
        13 => (KeyCode::Enter, modifiers),
        9 => {
            let code = if modifiers.shift {
                KeyCode::BackTab
            } else {
                KeyCode::Tab
            };
            (code, modifiers)
        }
        8 | 127 => (KeyCode::Backspace, modifiers),
        cp => {
            let ch = char::from_u32(cp)?;
            // Ignore C0/C1 control codepoints and Kitty private-use functional
            // key codepoints not represented in Bruiser's KeyCode.
            if ch.is_control() || (0xE000..=0xF8FF).contains(&cp) {
                return None;
            }
            (KeyCode::Char(ch), modifiers)
        }
    };

    if let KeyCode::Char(ch) = code {
        if ch.is_uppercase() {
            modifiers.shift = true;
        }
    }

    Some(KeyEvent { code, modifiers })
}

fn decode_csi_tilde(text: &str) -> Option<KeyEvent> {
    let mut parts = text.split(';');
    let code_num: u16 = parts.next()?.parse().ok()?;
    let modifiers = match parts.next() {
        Some(mod_part) => {
            let (_, mods, is_release) = parse_modifier_param(mod_part)?;
            if is_release {
                return None;
            }
            mods
        }
        None => KeyModifiers::NONE,
    };
    if parts.next().is_some() {
        return None;
    }

    let code = match code_num {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((code_num - 10) as u8),
        17..=21 => KeyCode::F((code_num - 11) as u8),
        23..=26 => KeyCode::F((code_num - 12) as u8),
        28..=29 => KeyCode::F((code_num - 15) as u8),
        31..=34 => KeyCode::F((code_num - 17) as u8),
        // 201~ (stray bracketed paste end) and unknown codes are discarded.
        _ => return None,
    };

    Some(KeyEvent { code, modifiers })
}

fn decode_csi_modified_key(text: &str, final_byte: u8) -> Option<KeyEvent> {
    let mut parts = text.split(';');
    let first = parts.next()?;
    let second = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    // Standard modified keys have `1;<mod>` (or `;<mod>` in rxvt/legacy).
    // Critically, `CSI <row> ; <col> R` with `first != "1"` is a Cursor
    // Position Report and must NOT be misread as F3.
    if !first.is_empty() && first != "1" {
        return None;
    }

    let (raw, modifiers, is_release) = parse_modifier_param(second)?;
    if is_release {
        return None;
    }

    // `CSI 1 ; 1 R` is a Cursor Position Report at (1, 1), never F3. Values
    // above 16 on `R` are also discarded as row-1 CPR columns rather than
    // lock-modified F3. `CSI 1 ; 2..=16 R` is an unavoidable protocol overlap
    // and is decoded as modified F3 (see module docs).
    if final_byte == b'R' && (raw == 1 || raw > 16) {
        return None;
    }

    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return None,
    };

    Some(KeyEvent { code, modifiers })
}

/// Parse an xterm / Kitty modifier parameter (`<mod>` or `<mod>:<event_kind>`).
/// Returns `(raw_value, modifiers, is_release)`.
///
/// Unknown modifier and lock-key bits (Super, Hyper, Meta, Caps Lock, Num Lock)
/// are ignored rather than causing the key to be dropped.
fn parse_modifier_param(param: &str) -> Option<(u16, KeyModifiers, bool)> {
    let mut sub = param.split(':');
    let raw: u16 = sub.next()?.parse().ok()?;
    if raw == 0 || raw > 256 {
        return None;
    }
    let is_release = match sub.next() {
        Some(kind) => kind.parse::<u8>().ok()? == 3,
        None => false,
    };
    if sub.next().is_some() {
        return None;
    }
    let mask = raw - 1;
    let modifiers = KeyModifiers {
        shift: (mask & 1) != 0,
        alt: (mask & 2) != 0,
        ctrl: (mask & 4) != 0,
    };
    Some((raw, modifiers, is_release))
}

fn decode_sgr_mouse(params: &[u8], is_release: bool) -> Option<MouseEvent> {
    let text = std::str::from_utf8(params).ok()?;
    let mut parts = text.split(';');
    let cb: u8 = parts.next()?.parse().ok()?;
    let cx = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
    let cy = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
    if parts.next().is_some() {
        return None;
    }

    let (kind, modifiers) = decode_mouse_cb(cb, is_release)?;
    Some(MouseEvent {
        kind,
        x: cx,
        y: cy,
        modifiers,
    })
}

fn mouse_cb_modifiers(cb: u8) -> KeyModifiers {
    KeyModifiers {
        shift: (cb & 0b0000_0100) != 0,
        alt: (cb & 0b0000_1000) != 0,
        ctrl: (cb & 0b0001_0000) != 0,
    }
}

fn decode_mouse_cb(cb: u8, sgr_release: bool) -> Option<(MouseEventKind, KeyModifiers)> {
    let button_number = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
    let motion = (cb & 0b0010_0000) != 0;

    let kind = match (button_number, motion, sgr_release) {
        (0, false, false) => MouseEventKind::Press(MouseButton::Left),
        (1, false, false) => MouseEventKind::Press(MouseButton::Middle),
        (2, false, false) => MouseEventKind::Press(MouseButton::Right),
        (0, false, true) => MouseEventKind::Release(MouseButton::Left),
        (1, false, true) => MouseEventKind::Release(MouseButton::Middle),
        (2, false, true) => MouseEventKind::Release(MouseButton::Right),
        (0, true, false) => MouseEventKind::Drag(MouseButton::Left),
        (1, true, false) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true, false) => MouseEventKind::Drag(MouseButton::Right),
        // Button 3 with motion is mouse move with no button held.
        (3, true, _) => MouseEventKind::Move,
        // Scroll wheel events (only on press/non-release).
        (4, false, false) => MouseEventKind::ScrollUp,
        (5, false, false) => MouseEventKind::ScrollDown,
        (6, false, false) => MouseEventKind::ScrollLeft,
        (7, false, false) => MouseEventKind::ScrollRight,
        // Malformed SGR button 3 release carries no button identity: discard.
        _ => return None,
    };

    Some((kind, mouse_cb_modifiers(cb)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(shift: bool, ctrl: bool, alt: bool) -> KeyModifiers {
        KeyModifiers { shift, ctrl, alt }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code))
    }

    fn key_mod(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent { code, modifiers })
    }

    fn parse_all(bytes: &[u8]) -> Vec<Event> {
        let mut parser = Parser::new();
        let now = Instant::now();
        let mut offset = 0;
        let mut out = Vec::new();
        while offset < bytes.len() {
            let n = parser.feed(&bytes[offset..], now);
            assert!(n > 0 || !parser.has_capacity(), "parser made no progress");
            offset += n;
            while let Some(ev) = parser.pop() {
                out.push(ev);
            }
        }
        parser.flush_expired(now + SEQUENCE_IDLE_TIMEOUT);
        while let Some(ev) = parser.pop() {
            out.push(ev);
        }
        out
    }

    fn parse_chunked(bytes: &[u8], chunk_size: usize) -> Vec<Event> {
        let mut parser = Parser::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for chunk in bytes.chunks(chunk_size) {
            let mut offset = 0;
            while offset < chunk.len() {
                let n = parser.feed(&chunk[offset..], now);
                assert!(n > 0 || !parser.has_capacity(), "parser made no progress");
                offset += n;
                while let Some(ev) = parser.pop() {
                    out.push(ev);
                }
            }
        }
        parser.flush_expired(now + SEQUENCE_IDLE_TIMEOUT);
        while let Some(ev) = parser.pop() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn ascii_uppercase_and_control_bytes_match_bruiser_behaviour() {
        assert_eq!(
            parse_all(b"aZ\r\t\x7f\x00\x01\x03\x08\x0a\x1a\x1c\x1f"),
            vec![
                key(KeyCode::Char('a')),
                key_mod(KeyCode::Char('Z'), mods(true, false, false)),
                key(KeyCode::Enter),
                key(KeyCode::Tab),
                key(KeyCode::Backspace),
                key_mod(KeyCode::Char(' '), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('a'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('c'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('h'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('j'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('z'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('4'), KeyModifiers::ctrl()),
                key_mod(KeyCode::Char('7'), KeyModifiers::ctrl()),
            ]
        );
    }

    #[test]
    fn utf8_and_alt_utf8_decode_cleanly() {
        let mut input = Vec::new();
        input.extend_from_slice("é日🐢É".as_bytes());
        input.push(0x1B);
        input.extend_from_slice("é".as_bytes());
        input.push(0x1B);
        input.extend_from_slice(b"A");
        input.push(0x1B);
        input.push(0x03); // Alt+Ctrl+c

        assert_eq!(
            parse_all(&input),
            vec![
                key(KeyCode::Char('é')),
                key(KeyCode::Char('日')),
                key(KeyCode::Char('🐢')),
                key_mod(KeyCode::Char('É'), mods(true, false, false)),
                key_mod(KeyCode::Char('é'), mods(false, false, true)),
                key_mod(KeyCode::Char('A'), mods(true, false, true)),
                key_mod(KeyCode::Char('c'), mods(false, true, true)),
            ]
        );

        // Lone ESC X (SOS introducer with no payload) resolves as Alt+Shift+X on timeout.
        assert_eq!(
            parse_all(b"\x1bX"),
            vec![key_mod(KeyCode::Char('X'), mods(true, false, true))]
        );
    }

    #[test]
    fn csi_ss3_and_modified_keys_cover_foot_ruckus_and_tmux() {
        let input = concat!(
            "\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F\x1b[Z",
            "\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF",
            "\x1bOP\x1bOQ\x1bOR\x1bOS",
            "\x1b[P\x1b[Q\x1b[S",
            "\x1b[1~\x1b[2~\x1b[3~\x1b[4~\x1b[5~\x1b[6~\x1b[7~\x1b[8~",
            "\x1b[15~\x1b[17~\x1b[18~\x1b[19~\x1b[20~\x1b[21~\x1b[23~\x1b[24~",
            "\x1b[[A\x1b[[E",
            "\x1b[1;2A\x1b[1;3B\x1b[1;5C\x1b[1;6D\x1b[1;8H\x1b[1;5P\x1b[1;2R",
            "\x1b[3;5~\x1b[5;2~"
        );

        assert_eq!(
            parse_all(input.as_bytes()),
            vec![
                key(KeyCode::Up),
                key(KeyCode::Down),
                key(KeyCode::Right),
                key(KeyCode::Left),
                key(KeyCode::Home),
                key(KeyCode::End),
                key_mod(KeyCode::BackTab, mods(true, false, false)),
                key(KeyCode::Up),
                key(KeyCode::Down),
                key(KeyCode::Right),
                key(KeyCode::Left),
                key(KeyCode::Home),
                key(KeyCode::End),
                key(KeyCode::F(1)),
                key(KeyCode::F(2)),
                key(KeyCode::F(3)),
                key(KeyCode::F(4)),
                key(KeyCode::F(1)),
                key(KeyCode::F(2)),
                key(KeyCode::F(4)),
                key(KeyCode::Home),
                key(KeyCode::Insert),
                key(KeyCode::Delete),
                key(KeyCode::End),
                key(KeyCode::PageUp),
                key(KeyCode::PageDown),
                key(KeyCode::Home),
                key(KeyCode::End),
                key(KeyCode::F(5)),
                key(KeyCode::F(6)),
                key(KeyCode::F(7)),
                key(KeyCode::F(8)),
                key(KeyCode::F(9)),
                key(KeyCode::F(10)),
                key(KeyCode::F(11)),
                key(KeyCode::F(12)),
                key(KeyCode::F(1)),
                key(KeyCode::F(5)),
                key_mod(KeyCode::Up, mods(true, false, false)),
                key_mod(KeyCode::Down, mods(false, false, true)),
                key_mod(KeyCode::Right, mods(false, true, false)),
                key_mod(KeyCode::Left, mods(true, true, false)),
                key_mod(KeyCode::Home, mods(true, true, true)),
                key_mod(KeyCode::F(1), mods(false, true, false)),
                key_mod(KeyCode::F(3), mods(true, false, false)),
                key_mod(KeyCode::Delete, mods(false, true, false)),
                key_mod(KeyCode::PageUp, mods(true, false, false)),
            ]
        );
    }

    #[test]
    fn key_release_subparameters_are_ignored() {
        assert_eq!(
            parse_all(b"\x1b[1;2:3A\x1b[3;2:3~k"),
            vec![key(KeyCode::Char('k'))]
        );
    }

    #[test]
    fn sgr_mouse_events_decode_press_release_drag_move_and_scroll() {
        let input = concat!(
            "\x1b[<0;10;5M",
            "\x1b[<0;10;5m",
            "\x1b[<1;300;40M",
            "\x1b[<2;1;1m",
            "\x1b[<32;12;6M",
            "\x1b[<35;15;7M",
            "\x1b[<64;2;3M",
            "\x1b[<65;2;3M",
            "\x1b[<66;2;3M",
            "\x1b[<67;2;3M",
            "\x1b[<20;4;5M" // Left press + Shift (4) + Ctrl (16)
        );
        assert_eq!(
            parse_all(input.as_bytes()),
            vec![
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Press(MouseButton::Left),
                    x: 9,
                    y: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Release(MouseButton::Left),
                    x: 9,
                    y: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Press(MouseButton::Middle),
                    x: 299,
                    y: 39,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Release(MouseButton::Right),
                    x: 0,
                    y: 0,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    x: 11,
                    y: 5,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Move,
                    x: 14,
                    y: 6,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    x: 1,
                    y: 2,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    x: 1,
                    y: 2,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollLeft,
                    x: 1,
                    y: 2,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollRight,
                    x: 1,
                    y: 2,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Press(MouseButton::Left),
                    x: 3,
                    y: 4,
                    modifiers: mods(true, true, false),
                }),
            ]
        );
    }

    #[test]
    fn mouse_release_without_button_identity_is_never_invented() {
        // X10 release (`cb = 35 -> 3`), rxvt release (`35`), and SGR button-3
        // release carry no button identity and must not fabricate Release(Left).
        let input = b"\x1b[M#!!\x1b[35;5;5M\x1b[<3;10;5m\x1b[<0;0;5M\x1b[<999;1;1Mq";
        assert_eq!(parse_all(input), vec![key(KeyCode::Char('q'))]);

        // X10 press with real button identity (Left = 32, col 1 = 33, row 1 = 33) works.
        assert_eq!(
            parse_all(b"\x1b[M !!"),
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Press(MouseButton::Left),
                x: 0,
                y: 0,
                modifiers: KeyModifiers::NONE,
            })]
        );
    }

    #[test]
    fn unsupported_sequences_never_leak_as_key_presses() {
        let input = concat!(
            "\x1b]0;Window Title\x07",
            "\x1b]52;c;SGVsbG8=\x1b\\",
            "\x1bP+q544e\x1b\\",
            "\x1b_Gi=1;AAAA\x1b\\",
            "\x1b[I\x1b[O",
            "\x1b[200~pasted text\r\x1b[A\x1b[201~",
            "\x1b[?62;1;2c",
            "\x1b[>1;10;0c",
            "\x1b[?2026;2$y",
            "\x1b[12;40R",
            "\x1b[1;40R",
            "\x1b[1;1R",
            "\x1b[?1u",
            "\x1bOz",
            "\x1b[1;2q",
            "k"
        );
        assert_eq!(parse_all(input.as_bytes()), vec![key(KeyCode::Char('k'))]);
    }

    #[test]
    fn csi_u_and_lock_bit_modifiers_decode_cleanly() {
        assert_eq!(
            parse_all(b"\x1b[27u\x1b[97;5u\x1b[13u\x1b[9;2u\x1b[127u\x1b[1;129A\x1b[1;69C"),
            vec![
                key(KeyCode::Esc),
                key_mod(KeyCode::Char('a'), KeyModifiers::ctrl()),
                key(KeyCode::Enter),
                key_mod(KeyCode::BackTab, mods(true, false, false)),
                key(KeyCode::Backspace),
                key(KeyCode::Up),
                key_mod(KeyCode::Right, KeyModifiers::ctrl()),
            ]
        );
        // CSI u release event (`:3`) is ignored.
        assert_eq!(parse_all(b"\x1b[97;1:3uk"), vec![key(KeyCode::Char('k'))]);
    }

    #[test]
    fn embedded_ctrl_c_in_string_or_paste_does_not_quit_early() {
        // An embedded 0x03 inside a normal terminated OSC or bracketed paste
        // must not masquerade as an intentional Ctrl+C quit command.
        assert_eq!(
            parse_all(b"\x1b]0;title\x03rest\x07\x1b[200~hello\x03world\x1b[201~k"),
            vec![key(KeyCode::Char('k'))]
        );
    }

    #[test]
    fn multi_button_x10_release_does_not_guess_and_recovers() {
        // Press Left, press Right, ambiguous release -> discarded, mask cleared.
        // Then press Middle, release -> known Middle release.
        let input = b"\x1b[M !!\x1b[M\"!!\x1b[M#!!\x1b[M!!!\x1b[M#!!";
        let kinds: Vec<_> = parse_all(input)
            .into_iter()
            .filter_map(|ev| match ev {
                Event::Mouse(m) => Some(m.kind),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                MouseEventKind::Press(MouseButton::Left),
                MouseEventKind::Press(MouseButton::Right),
                MouseEventKind::Press(MouseButton::Middle),
                MouseEventKind::Release(MouseButton::Middle),
            ]
        );
    }

    #[test]
    fn two_event_step_reserves_queue_room_under_backpressure() {
        let mut parser = Parser::new();
        let now = Instant::now();
        // Fill queue to MAX_EVENTS - 1, then enter MaybeString (`ESC P`).
        assert_eq!(
            parser.feed(&vec![b'a'; MAX_EVENTS - 1], now),
            MAX_EVENTS - 1
        );
        assert_eq!(parser.feed(b"\x1bP", now), 2);
        // Next byte `h` would emit 2 events (Alt+P and 'h'), so feed stops cleanly.
        assert_eq!(parser.feed(b"h", now), 0);
        assert!(!parser.has_capacity());
        // Popping one event makes room for 2 (254 + 2 == 256).
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('a'))));
        assert!(parser.has_capacity());
        assert_eq!(parser.feed(b"h", now), 1);
        assert_eq!(parser.queued_events(), MAX_EVENTS);
        let events: Vec<_> = std::iter::from_fn(|| parser.pop()).collect();
        assert_eq!(
            events[events.len() - 2..],
            [
                key_mod(KeyCode::Char('P'), mods(true, false, true)),
                key(KeyCode::Char('h'))
            ]
        );
    }

    #[test]
    fn escape_disambiguation_and_incomplete_sequence_expiry() {
        let mut parser = Parser::new();
        let t0 = Instant::now();

        // Lone Esc waits until ESC_TIMEOUT.
        assert_eq!(parser.feed(b"\x1b", t0), 1);
        assert!(!parser.has_events());
        assert_eq!(parser.next_deadline(), Some(t0 + ESC_TIMEOUT));
        parser.flush_expired(t0 + ESC_TIMEOUT - Duration::from_millis(1));
        assert!(!parser.has_events());
        parser.flush_expired(t0 + ESC_TIMEOUT);
        assert_eq!(parser.pop(), Some(key(KeyCode::Esc)));
        assert_eq!(parser.next_deadline(), None);

        // Esc followed by CSI before timeout produces Up, never Esc.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(parser.feed(b"\x1b", t1), 1);
        assert_eq!(parser.feed(b"[A", t1 + Duration::from_millis(5)), 2);
        assert_eq!(parser.pop(), Some(key(KeyCode::Up)));
        assert_eq!(parser.pop(), None);

        // Double Esc followed by CSI emits Esc then Up.
        assert_eq!(parser.feed(b"\x1b\x1b[A", t1), 4);
        assert_eq!(parser.pop(), Some(key(KeyCode::Esc)));
        assert_eq!(parser.pop(), Some(key(KeyCode::Up)));

        // Incomplete CSI survives ESC_TIMEOUT, then expires at SEQUENCE_IDLE_TIMEOUT.
        assert_eq!(parser.feed(b"\x1b[1;5", t1), 5);
        assert!(!parser.has_events());
        parser.flush_expired(t1 + ESC_TIMEOUT);
        assert_eq!(parser.pending_len(), 5);
        parser.flush_expired(t1 + SEQUENCE_IDLE_TIMEOUT);
        assert!(!parser.has_events());
        assert_eq!(parser.pending_len(), 0);
        assert_eq!(parser.feed(b"ok", t1 + SEQUENCE_IDLE_TIMEOUT), 2);
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('o'))));
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('k'))));

        // Truncated UTF-8 survives ESC_TIMEOUT, then expires at SEQUENCE_IDLE_TIMEOUT.
        let t2 = t1 + Duration::from_secs(2);
        assert_eq!(parser.feed(&[0xE2, 0x98], t2), 2);
        parser.flush_expired(t2 + ESC_TIMEOUT);
        assert_eq!(parser.pending_len(), 2);
        parser.flush_expired(t2 + SEQUENCE_IDLE_TIMEOUT);
        assert_eq!(parser.pending_len(), 0);
        assert_eq!(parser.feed(b"y", t2 + SEQUENCE_IDLE_TIMEOUT), 1);
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('y'))));
    }

    #[test]
    fn arbitrary_byte_splits_produce_identical_events() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"abZ\r\x1b[A\x1b[1;5C\x1b[15~");
        stream.extend_from_slice("é日🐢".as_bytes());
        stream.extend_from_slice(b"\x1b]0;ignored title\x07");
        stream.extend_from_slice(b"\x1bPignored dcs\x1b\\");
        stream.extend_from_slice(b"\x1b[<0;5;3M\x1b[<0;5;3m");
        stream.extend_from_slice(b"\x1b");
        stream.extend_from_slice("é".as_bytes());
        stream.extend_from_slice(b"\x1b[?2026;2$yq");

        let whole = parse_all(&stream);
        for chunk_size in [1, 2, 3, 4, 5, 7, 13] {
            assert_eq!(
                parse_chunked(&stream, chunk_size),
                whole,
                "mismatch at chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn backpressure_never_silently_discards_valid_input() {
        let mut parser = Parser::new();
        let now = Instant::now();
        // Mix single-byte keys and multi-byte CSI sequences well past MAX_EVENTS.
        let mut input = Vec::new();
        let mut expected = Vec::new();
        for i in 0..400 {
            if i % 2 == 0 {
                input.push(b'a');
                expected.push(key(KeyCode::Char('a')));
            } else {
                input.extend_from_slice(b"\x1b[A");
                expected.push(key(KeyCode::Up));
            }
        }

        let mut offset = 0;
        let mut got = Vec::new();
        while offset < input.len() {
            let consumed = parser.feed(&input[offset..], now);
            assert!(parser.queued_events() <= MAX_EVENTS);
            offset += consumed;
            if consumed == 0 {
                assert!(!parser.has_capacity());
            }
            while let Some(ev) = parser.pop() {
                got.push(ev);
            }
        }
        parser.flush_expired(now + ESC_TIMEOUT);
        while let Some(ev) = parser.pop() {
            got.push(ev);
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn floods_and_malformed_input_stay_bounded_and_recover() {
        let mut parser = Parser::new();
        let now = Instant::now();

        // 100 KiB OSC flood uses O(1) pending buffer and leaks zero keys.
        let mut osc_flood = Vec::with_capacity(100_010);
        osc_flood.extend_from_slice(b"\x1b]0;");
        osc_flood.resize(100_004, b'x');
        osc_flood.push(0x07);
        osc_flood.push(b'z');
        assert_eq!(parser.feed(&osc_flood, now), osc_flood.len());
        assert_eq!(parser.pending_len(), 0);
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('z'))));
        assert_eq!(parser.pop(), None);

        // 100 KiB oversized CSI flood stays within MAX_SEQUENCE_BYTES and leaks zero keys.
        parser.feed(b"\x1b[", now);
        let chunk = [b'1'; 1024];
        for _ in 0..100 {
            parser.feed(&chunk, now);
            assert!(parser.pending_len() <= MAX_SEQUENCE_BYTES + 2);
        }
        parser.feed(b"Az", now);
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('z'))));
        assert_eq!(parser.pop(), None);

        // Invalid UTF-8 (overlong, surrogate, stray continuation, 0xFF, truncated) recovers.
        let bad_utf8: &[u8] = &[0xC0, 0xAF, 0xED, 0xA0, 0x80, 0x80, 0xFF, 0xE2, 0x98, b'a'];
        assert_eq!(parse_all(bad_utf8), vec![key(KeyCode::Char('a'))]);

        // Deterministic chaotic byte fuzzing never panics, stays bounded, and recovers.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut chaos = Vec::with_capacity(10_000);
        for _ in 0..10_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            chaos.push((seed & 0xFF) as u8);
        }
        let mut offset = 0;
        while offset < chaos.len() {
            let n = parser.feed(&chaos[offset..], now);
            assert!(parser.pending_len() <= MAX_SEQUENCE_BYTES + 2);
            assert!(parser.queued_events() <= MAX_EVENTS);
            offset += n;
            while parser.pop().is_some() {}
        }
        parser.flush_expired(now + SEQUENCE_IDLE_TIMEOUT);
        while parser.pop().is_some() {}
        assert_eq!(parser.pending_len(), 0);
        assert_eq!(parser.feed(b"q", now + SEQUENCE_IDLE_TIMEOUT), 1);
        assert_eq!(parser.pop(), Some(key(KeyCode::Char('q'))));
    }
}
