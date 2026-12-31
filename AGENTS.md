# AGENTS.md

GitHub is the engineering source of truth for this repository.
[`ROADMAP.md`](ROADMAP.md) is the authoritative development plan.

## This product

Bruiser is the independent immediate-mode terminal UI library for Jupiter Mission, written in Rust.

- It owns the cell and buffer model, drawing, geometry, style, backend, terminal lifecycle, Unicode width, input and a small widget interface.
- Bruiser implements its own TUI foundations from first principles. Do not wrap, extend or fork another terminal UI framework, and do not re-export foreign TUI types.
- Bruiser owns its API. Compatibility with another terminal UI library is not a requirement.
- Keep Bruiser's own technical identity. Do not copy another library's API merely to look familiar.
- Bruiser is part of BrawlerTUI by Jupiter Mission, the modular Rust toolkit comprising Bruiser, Brawl, Rumble and Blutto.
- Crossterm is the current low-level backend. Established low-level dependencies are permitted where justified, and must stay behind Bruiser's own types.
- Higher-level widgets, components and themes belong in Brawl, which depends on Bruiser.
- Bruiser is useful on its own. It must not require MoonPie, Rumble, Ruckus, Blutto or Brawl.
- Implemented now: Phase 1 core, Phase 2 (differential redraw, mouse input, cursor placement, live resize), two examples, and automated tests.
- The crates.io package is `brawlertui-bruiser`. Keep the library name `bruiser`, so code says `use bruiser::...`.
- Still open: checks in terminals other than foot and Ruckus.
- Do not describe Bruiser as a finished framework, or as published on crates.io.

## Rules

- Rust is the default implementation language.
- Keep the product independently useful.
- Prefer simple, idiomatic, maintainable Rust.
- Keep dependencies few and justified.
- Avoid speculative abstractions and premature framework expansion.
- Preserve approved product names, terminology, identity and scope.
- Protect experimental branches, uncommitted work and existing test evidence.
- Use persistent worktrees for substantial implementation.
- Run engineering checks locally. Do not add or trigger GitHub Actions unless Finn asks.
- Distinguish implemented, verified, unverified and planned functionality.
- Never present a planned feature as working.
- Do not publish private handovers or retired strategic ideas as current direction.
- Obtain Finn's explicit approval before merging, publishing crates, changing visibility, or expanding scope.

## Local checks

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --examples
```
