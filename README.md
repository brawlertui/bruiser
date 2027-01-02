# Bruiser

> **Active development has moved to [brawlertui/brawlertui](https://github.com/brawlertui/brawlertui).** Bruiser remains an independent crate ([`brawlertui-bruiser`](https://crates.io/crates/brawlertui-bruiser) on crates.io); this repository, its tags (`v0.1.0`, `v0.1.1`) and published releases remain accessible.

Independent immediate-mode terminal UI library for Rust.

Bruiser draws a grid of cells, handles terminal setup and restore, and leaves input with the application. It is useful on its own. Combining it with other BrawlerTUI projects is optional.

**Status: Phase 2.** Drawing, input and resizing work. The API can still change. What comes next is in the [roadmap](ROADMAP.md).

Bruiser implements its own TUI foundations from first principles. It owns its API and implementation. Established low-level dependencies such as Crossterm are permitted where justified. Bruiser is part of the core toolkit of [BrawlerTUI](https://github.com/brawlertui), a terminal-focused ecosystem.

## What works now

- A cell buffer with grapheme clusters and display width
- Immediate-mode drawing, sending only the cells that changed
- A full repaint after a resize or a failed frame
- Basic rectangles, which can be split in two
- Text measuring that matches what is drawn
- Colours and text style
- A backend trait, with Crossterm as the first backend
- Terminal raw mode, alternate screen, and restore, including after a panic
- Keyboard, mouse and resize events. Mouse capture is off until you ask for it
- Cursor placement
- A small widget trait

Higher-level widgets, components and themes live in [Brawl](https://github.com/brawlertui/brawlertui/tree/main/brawl), a separate library built on Bruiser. It is on crates.io as [`brawlertui-brawl`](https://crates.io/crates/brawlertui-brawl).

## Use it

The package is named `brawlertui-bruiser`. In code, the library is `bruiser`.

```toml
[dependencies]
brawlertui-bruiser = "0.1"
```

```rust
use bruiser::{Terminal, Text};
```

It needs Rust 1.85 or later. The tests pass with Rust 1.85.0 and 1.100.1 on Linux. It has been verified in the foot and Ruckus terminals on Arch Linux, and not yet in others. Release 0.1.0 compiled for Windows and for macOS on Apple silicon; neither non-Linux platform has been run, and non-Linux builds have not yet been re-checked for 0.1.1.

## Try it

From a copy of this repository:

```
cargo run --example hello
```

Press `q` or Esc to leave. The example decides that, not the library.

```
cargo run --example sketch
```

A small canvas: drag to paint, right-drag to erase, type to write, and resize the window. F2 turns the mouse off and on. The mouse needs a terminal that reports it. Esc leaves.

## BrawlerTUI

| Name | Role |
| --- | --- |
| **Bruiser** | TUI core (this crate) |
| **Brawl** | Higher-level widgets, components and themes |
| **Blutto** | CLI framework (planned) |
| **Rumble** | Pixel graphics toolkit for Wayland |

MoonPie and Ruckus are independent companion projects.

Each library is meant to be useful on its own. No desktop or distribution is required. Brawl and the optional `brawlertui` crate are built on Bruiser.

## Licence

[MIT](LICENSE). Use it for anything.
