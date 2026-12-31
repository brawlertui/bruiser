# Roadmap

The one plan for Bruiser. A box is ticked when the thing works, or the decision is made.

## Decided

- [x] Written in Rust
- [x] Independent TUI core, written from first principles. Bruiser owns its API. Compatibility with another terminal UI library is not a requirement
- [x] Immediate-mode drawing into a cell buffer
- [x] Crossterm is the first backend. Other backends can follow when there is a real need
- [x] Useful on its own. No MoonPie, Rumble or Ruckus requirement
- [x] Higher-level widgets, components and themes belong in Brawl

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
- [x] Tested compiler: `rustc 1.100.1`. A compile on rustc 1.85 itself was not run, because that toolchain is not installed on this laptop
- [x] No third-party terminal UI crate in `Cargo.toml`, `Cargo.lock`, or `cargo tree`

Not verified yet: a compile on rustc 1.85 itself, and any terminal emulator other than foot and Ruckus.

Mouse input needs a terminal that reports it. Ruckus does not yet, so `sketch` works there from the keyboard only.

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

## Later

- [ ] Further layout helpers, once a real screen needs them
- [ ] More backends, only when a real use appears
- [ ] Brawl widgets built on this crate

## Not planned

- Depending on another terminal UI framework, or matching its API for compatibility
- Collecting operating-system data
- Requiring any other Jupiter Mission product
