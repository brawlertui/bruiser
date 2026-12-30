# Roadmap

The one plan for Bruiser. A box is ticked when the thing works, or the decision is made.

## Decided

- [x] Written in Rust
- [x] Independent TUI core, written from first principles. Bruiser owns its API. Compatibility with another terminal UI library is not a requirement
- [x] Immediate-mode drawing into a cell buffer
- [x] Crossterm is the first backend. Other backends can follow when there is a real need
- [x] Useful on its own. No Tenrin, Starfield, Rumble or Ruckus requirement
- [x] Higher-level widgets, components and themes belong in Brawl

## Verified behaviour

Checked on 30 December 2026 with `rustc 1.100.1`:

- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets -- -D warnings`
- [x] `cargo test --locked`: 43 tests passed
- [x] `cargo build --locked --examples`
- [x] Hello World in a pseudo-terminal: the three lines drew, `q` quit, and the terminal was restored
- [x] Declared minimum Rust version: 1.85, matching edition 2024 and `unicode-segmentation` 1.14
- [x] Tested compiler: `rustc 1.100.1`. A compile on rustc 1.85 itself was not run, because that toolchain is not installed on this laptop
- [x] No third-party terminal UI crate in `Cargo.toml`, `Cargo.lock`, or `cargo tree`

Not verified yet: a compile on rustc 1.85 itself, every terminal emulator, mouse input, or a live resize.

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

- [ ] Double buffering and differential redraw
- [ ] Mouse events
- [ ] Cursor placement
- [ ] Resize checks in a live terminal
- [ ] A second example that uses keys beyond quit

## Later

- [ ] Layout helpers, once a real screen needs them
- [ ] More backends, only when a real use appears
- [ ] Brawl widgets built on this crate

## Not planned

- Depending on another terminal UI framework, or matching its API for compatibility
- Collecting operating-system data
- Requiring any other Jupiter Mission product
