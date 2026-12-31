# Bruiser

Independent immediate-mode terminal UI library for Rust.

Bruiser draws a grid of cells, handles terminal setup and restore, and leaves input with the application. It is useful on its own. Combining it with other Jupiter Mission products is optional.

**Status: Phase 2.** Drawing, input and resizing work. The API can still change. What comes next is in the [roadmap](ROADMAP.md).

Bruiser implements its own TUI foundations from first principles. It owns its API and implementation. Established low-level dependencies such as Crossterm are permitted where justified. Bruiser is part of Brawler, Jupiter Mission's modular Rust toolkit.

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

Higher-level widgets, components and themes live in [Brawl](https://github.com/jupitermission/brawl), a separate library built on Bruiser. Its first widgets work, and it has not been released.

## Try it

The declared minimum is Rust 1.85, but it has only been tested with Rust 1.100.1, in the foot and Ruckus terminals on Arch Linux.

```
cargo run --example hello
```

Press `q` or Esc to leave. The example decides that, not the library.

```
cargo run --example sketch
```

A small canvas: drag to paint, right-drag to erase, type to write, and resize the window. F2 turns the mouse off and on. The mouse needs a terminal that reports it; Ruckus does not yet. Esc leaves.

## Brawler

| Name | Role |
| --- | --- |
| **Bruiser** | TUI core (this crate) |
| **Brawl** | Higher-level widgets, components and themes |
| **Blutto** | CLI framework (planned) |
| **Rumble** | Pixel graphics toolkit for Wayland |

MoonPie and Ruckus are separate Jupiter Mission projects.

Each library is meant to be useful on its own. No desktop or distribution is required. Brawl is the only other project that uses Bruiser so far.

## Licence

[MIT](LICENSE). Use it for anything.
