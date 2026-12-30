# Bruiser

Independent immediate-mode terminal UI library for Rust.

Bruiser draws a grid of cells, handles terminal setup and restore, and leaves input with the application. It is useful on its own. Combining it with other Jupiter Mission products is optional.

**Status: Phase 1.** The first drawing core works. The API can still change. What comes next is in the [roadmap](ROADMAP.md).

Ratatui is an architectural inspiration. Bruiser is not a wrapper around Ratatui, a fork of Ratatui, or an extension of Ratatui.

## What works now

- A cell buffer with grapheme clusters and display width
- Immediate-mode drawing
- Basic rectangles
- Colours and text style
- A backend trait, with Crossterm as the first backend
- Terminal raw mode, alternate screen, and restore, including after a panic
- Keyboard and resize events
- A small widget trait

Differential redraw, mouse input, and higher-level widgets are later work. Widgets, themes and controls will live in [Brawl](https://github.com/jupitermission), once that library exists.

## Try it

It needs Rust.

```
cargo run --example hello
```

Press `q` or Esc to leave. The example decides that, not the library.

## Family

| Name | Role |
| --- | --- |
| **Bruiser** | TUI core (this crate) |
| **Brawl** | Higher-level widgets, components and themes |
| **Blutto** | CLI framework (planned) |
| **Rumble** | Native Wayland toolkit |
| **Ruckus** | Terminal emulator |

Each library is meant to be useful on its own. Tenrin Linux and Starfield DE are adopters, not requirements.

## Licence

[MIT](LICENSE). Use it for anything.
