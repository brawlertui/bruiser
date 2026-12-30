# Contributing

Thank you for helping with Bruiser.

Bruiser is an independent terminal UI library. It is useful on its own. Combining it with other Jupiter Mission products is optional.

## How to contribute

1. Read [`README.md`](README.md), [`ROADMAP.md`](ROADMAP.md) and [`AGENTS.md`](AGENTS.md).
2. Keep the change small and focused.
3. Check it locally.
4. Open a pull request that says what changed and how it was checked.

GitHub is the engineering source of truth. [`ROADMAP.md`](ROADMAP.md) is the development plan for this repository.

## What we ask

- Use Rust. Prefer simple, idiomatic, maintainable code.
- Keep Bruiser independently useful.
- Do not add another terminal UI library as a dependency.
- Do not wrap, extend or fork another terminal UI library. API compatibility with another terminal UI library is not a goal.
- A low-level library such as Crossterm is fine when the need is real. Keep Bruiser's public types independent of that backend.
- Say what works today. Do not present planned work as finished.
- Do not add speculative abstractions or widen the product without approval.
- Keep the approved name, wording and scope.

Finn approves merges, crate publication, visibility changes and scope changes.

Private notes and retired ideas are not current direction.
