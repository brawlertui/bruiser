# Roadmap

> **Active roadmap moved:** Bruiser development and planning now live in the [BrawlerTUI workspace roadmap](https://github.com/brawlertui/brawlertui/blob/main/ROADMAP.md). This file is kept as the pre-switch record through release 0.1.1.

The one plan for Bruiser. A box is ticked when the thing works, or the decision is made.

## Decided

- [x] Written in Rust
- [x] Independent TUI core, written from first principles. Bruiser owns its API. Compatibility with another terminal UI library is not a requirement
- [x] Immediate-mode drawing into a cell buffer
- [x] Crossterm is the first backend. Other backends can follow when there is a real need
- [x] Useful on its own. No MoonPie, Rumble or Ruckus requirement
- [x] Higher-level widgets, components and themes belong in Brawl
- [x] Part of the core toolkit of BrawlerTUI. The crates.io package is `brawlertui-bruiser`; the repository, the library name and `use bruiser::...` stay as they are

## Verified behaviour

Checked on 31 December 2026 with `rustc 1.100.1`:

- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets -- -D warnings`
- [x] `cargo test --locked`: 77 tests passed, in debug and release builds
- [x] `cargo build --locked --examples`
- [x] Both examples in foot 1.29.0 on Hyprland: drawing, typing, the cursor, live resizing and quitting
- [x] Both examples in Ruckus `14d5074`: drawing, typing, the cursor, live resizing and quitting, and a panic gave the shell back
- [x] In foot and in Ruckus, 40 frames alternating wide and narrow text left the same pixels as a full repaint
- [x] In a pseudo-terminal: 200 equal frames sent only the first one, and the terminal was restored after a quit, an error, a panic and a caught panic
- [x] In a pseudo-terminal: a panic caught inside the drawing callback set the terminal up again before the frame was drawn
- [x] In a pseudo-terminal: a 500 ms poll ended on time in six runs under a nonstop stream of ignored events
- [x] In a pseudo-terminal: scripted mouse input painted, erased and stopped with capture off
- [x] In foot, by hand: Finn checked the mouse in `sketch`
- [x] Declared minimum Rust version: 1.85, matching edition 2024 and `unicode-segmentation` 1.14
- [x] Tested compiler: `rustc 1.100.1`. Rust 1.85.0 was checked later: see [Release 0.1.0](#release-010)
- [x] No third-party terminal UI crate in `Cargo.toml`, `Cargo.lock`, or `cargo tree`

Not verified yet: any terminal emulator other than foot and Ruckus.

Mouse input needs a terminal that reports it. Ruckus did not when these checks were made. It has gained mouse reporting since, and its own automated checks cover `sketch`.

Known limit: terminals disagree on the width of some characters. Bruiser places the next drawn cell explicitly after each non-ASCII character, but a terminal that draws one wider than expected can still cover a neighbour that did not change.

## Phase 1: Minimal rendering core

- [x] Cell and buffer model, including grapheme clusters and display width
- [x] Immediate-mode drawing
- [x] Rectangle geometry
- [x] Style and colour, including 16 named colours, indexed colour and RGB
- [x] Backend trait and Crossterm backend
- [x] Terminal lifecycle: raw mode, alternate screen, restore after error or panic
- [x] Keyboard and resize events, delivered to the application
- [x] Widget trait and a small text widget
- [x] Hello World example
- [x] Automated tests for the core

## Phase 2: A steadier terminal

- [x] Double buffering and differential redraw
- [x] Full repaint after a failed frame
- [x] Cursor placement
- [x] Resize checks in a live terminal
- [x] A second example that uses keys beyond quit
- [x] Mouse events

## Foundations for Brawl

Small additions that Brawl's first widgets need. They belong here because Brawl must not measure text differently from the buffer that draws it.

- [x] `graphemes`: each drawn character with its width, used by the buffer itself
- [x] `Rect::split_top` and `Rect::split_left`

Checked with `rustc 1.100.1`: formatting, Clippy, 81 tests and both example builds.

## Corrections

- [x] Leave out the 12 invisible characters that change text direction (U+061C, U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069), in drawing and in `graphemes`. They could make a name or path read in a false order in a terminal that reorders text. Arabic and Hebrew letters, accents, joiners and emoji are unchanged

Checked with `rustc 1.100.1`: formatting, Clippy, 83 tests and both example builds. The tests of Brawl `82b0aaf` pass with this change.

Checked by eye in a container, in VTE 0.80.1 and Konsole 25.04.2: before, `song` + U+202E + `gpj.exe` read as ending in `.jpg`, and the next column was reversed too. After, it reads `songgpj.exe` and the column stays put. pterm 0.83 looked the same before and after. Ordinary Arabic, Hebrew, Persian, accented and emoji text gave identical pixels in all three.

## Release 0.1.0

The first release, [published on crates.io](https://crates.io/crates/brawlertui-bruiser/0.1.0) as `brawlertui-bruiser` on 1 January 2027.

- [x] Package name, metadata and a short list of packaged files: source, examples, README and licence
- [x] Library name still `bruiser`
- [x] A front page for the API documentation, with an example the tests compile
- [x] Rust 1.85.0: Clippy, 83 tests and the documentation example in debug and release builds, and both example builds
- [x] Rust 1.100.1 and 1.101.0, the newest stable on 31 December 2026: the same, plus formatting and documentation with no warnings
- [x] The tests also pass with `unicode-width` 0.2.0, the oldest version allowed
- [x] Brawl `a126362` passes its 34 tests on Rust 1.85.0 with this package and no change to its source
- [x] `cargo publish --dry-run`
- [x] Finn's approval, then `cargo publish` from commit `adb280a3f41db766c1b05fa50dd82704170ca973`
- [x] Annotated tag `v0.1.0` on that commit
- [x] The published package matches the commit. Its SHA-256 checksum is `269cf2a79ecf97b4c179cc947a3a7f5a40b05907a519ae279d8826ef666480ea`
- [x] A new project builds with the published package on Rust 1.85.0 and 1.101.0
- [x] The [API documentation](https://docs.rs/brawlertui-bruiser/0.1.0/bruiser/) is on docs.rs

Compiles for Windows (`x86_64-pc-windows-msvc`) and macOS on Apple silicon (`aarch64-apple-darwin`). It has not been run on either, so nothing is claimed about how it behaves there.

About 120 public items, mostly fields and enum variants with plain names, have no documentation comment of their own.

Later versions of 0.1 must stay compatible with this one. Adding a key, an event or a style field would break that, because applications can match and build those types directly, so such a change means 0.2.0.

## Release 0.1.1

[Published on crates.io](https://crates.io/crates/brawlertui-bruiser/0.1.1) as `brawlertui-bruiser` on 1 January 2027. Replaces Crossterm's input reader on Linux with **Jab**, Bruiser's own internal non-blocking Linux input reader and incremental bounded parser behind `CrosstermBackend`.

### Release notes

- **Internal Linux input reader (`jab`):** Bruiser now reads terminal input on Linux through its own non-blocking descriptor reader and incremental bounded parser behind `CrosstermBackend`, without altering `stdin` or `stdout` file flags.
- **Fixes 100% CPU spin on terminal hang-up when `SIGHUP` is ignored:** When a terminal window closes mid-session and the application ignores `SIGHUP`, Bruiser now detects EOF/hang-up and exits cleanly instead of spinning at 100% CPU. (When `SIGHUP` is not ignored, 0.1.0 also exits via `SIGHUP`.)
- **Bounded, panic-safe payload handling:** Bruiser never enables bracketed paste mode itself, so ordinary pastes still arrive as normal typing, just as in 0.1.0. If bracketed paste sequences (`\x1b[200~`…`\x1b[201~`) or unsupported OSC/DCS/APC/oversized CSI payloads are emitted anyway, Jab absorbs them in bounded memory and never turns discarded payloads into keyboard commands after a timeout. Normal `leave()` and panic-hook draining clean up in-flight payloads while still in raw mode; the blind `TCIFLUSH` lockup is fixed, and multi-megabyte pastes with no gap recover cleanly after a caught panic.
- **Confirmed performance improvements (Linux PTY benchmark in `benchmarks/input_bench/`):**
  - Plain ASCII key throughput is roughly 2.5–3x faster than Crossterm 0.29 (~26–33M vs ~7–13M keys/s).
  - Unpaced 20 KB bursts drain cleanly in Jab (~19–33M keys/s), whereas Crossterm 0.29 stalls and times out after 5 s.
  - Single-key latency (~7–8 µs p50 for both, with Crossterm often slightly ahead), idle CPU (0.00 ms for both at 10 ms tick resolution), and peak memory (`VmHWM` ~2.8 MiB for both) showed no confirmed improvement and are not claimed.
- **No public API changes:** Drop-in 0.1.x compatible with Brawl, Binki Scanner, and Playground. Minimum supported Rust version remains 1.85.

### Known limitations

- **Caught-panic canonical-mode gap lockup (narrow):** After a caught panic, the terminal sits in ordinary canonical (line) mode until the application's next Bruiser call re-enters raw mode. If more than ~4 KiB of bracketed paste with no line breaks arrives during that gap, Linux discards the excess bytes including the end marker (`\x1b[201~`), leaving the resumed parser ignoring typing and `Ctrl+C` until another bracketed paste closes it. With no gap, 5 MB pastes recovered every time. Recorded as a future Jab improvement.
- **Linux non-controlling TTY permission limitation (B2):** When `stdin` is a TTY that is not the process's controlling terminal (so `/dev/tty` cannot be used) and the effective UID lacks read permission to reopen that PTY inode via `/proc/self/fd/0` or `/dev/pts/<minor>`, Jab returns an explicit `io::Error` (`PermissionDenied` or `NotFound`) rather than falling back to blocking `stdin` or mutating `O_NONBLOCK` on fd 0.
- **Late uncaught-panic payloads:** Bounded panic draining reduces but cannot eliminate late paste bytes reaching the shell if a paste continues streaming past 200 ms after an uncaught panic, or on `SIGKILL`.
- **Tested platforms:** Only Linux (`x86_64` Arch Linux) was tested for 0.1.1. Windows and macOS builds were not checked for 0.1.1; non-Linux platforms continue to use Crossterm's input reader and remain unverified at runtime.

### Verification status

Simulated PTY testing and automated checks (completed on Rust 1.85.0 and Rust 1.100.1 on Linux):

- [x] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, examples, and docs (`-D warnings`)
- [x] Full test suite (179/179 tests) in debug and release builds, both with a controlling PTY and headless, plus 25/25 Linux PTY integration tests
- [x] Headless **simulated PTY** runs of `sketch` and `hello` with `TERM` set to `foot`, `xterm-256color`, and `tmux-256color` (one Linux PTY with three `TERM` values; not live terminal verification)
- [x] Downstream compatibility verified locally against Brawl (34 tests), Binki Scanner (121 tests, 3 ignored), and Playground (20 tests)
- [x] Independent Claude review accepted

Real terminal verification and publication:

- [x] Hands-on verification by Finn in **foot** on 1 January 2027 (`sketch` interactive input/Alt/Unicode/mouse/resize/restore and `hello` window closure with `SIGHUP` ignored)
- [x] Hands-on verification by Finn in **Ruckus** on 1 January 2027 (`sketch` interactive input/Alt/Unicode/mouse/resize/restore and `hello` window closure with `SIGHUP` ignored)
- [ ] **tmux**: not installed on this machine; remains unverified unless installed and tested
- [x] Finn's approval, then `cargo publish` from commit `d0a834ad275f9b88cb09e62c7260b18b4fa231bd` ([PR #14](https://github.com/brawlertui/bruiser/pull/14))
- [x] Annotated tag `v0.1.1` on that commit
- [x] The published package matches the commit. Its SHA-256 checksum is `68ac4c8b3d44e663986ddd6ec7074c80d1cb30b175e4eb03dcec07d5a210fc79` (owner: `sfinneganx`)
- [x] A fresh consumer project builds and passes its tests with the published package (`=0.1.1`) on Rust 1.85.0 and 1.100.1
- [x] The [API documentation](https://docs.rs/brawlertui-bruiser/0.1.1/bruiser/) is live on docs.rs

## Later

- [ ] Jab: resolve the remaining caught-panic canonical-mode gap lockup (when >4 KiB of newline-free bracketed paste arrives between panic restoration and the next Bruiser call)
- [ ] Jab: extract Jab into its own repository and standalone `brawlertui-jab` crate once its internal API settles (future roadmap milestone, not part of 0.1.1)
- [ ] Further layout helpers, once a real screen needs them
- [ ] More backends, only when a real use appears
- [x] Brawl widgets built on this crate. Brawl's first widgets work

## Not planned

- Depending on another terminal UI framework, or matching its API for compatibility
- Collecting operating-system data
- Requiring any other BrawlerTUI project
