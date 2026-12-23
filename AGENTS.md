# Repository Rules for AI Agents

These rules define how code is structured in PMP. Follow them for all new
code and for any existing code you touch. Migrating older code that predates
these rules is tracked as a separate refactor task.

## Project Structure

- **Integration tests live in `tests/`** at the repository root. This is
  Cargo's standard location; each top-level file is compiled as a separate
  test crate and may only use the public API of the `pmp` library. Do not
  rename this folder.
- **Unit tests are always in a separate file**, never inline in the source
  module. Declare them with `#[cfg(test)] mod tests;` and place the tests in
  the sibling `tests.rs` (or `tests/` directory for larger suites), for
  example `src/app.rs` -> `src/app/tests.rs`.
- **One primary type per file**: each struct or enum lives in its own file
  together with its inherent implementation and directly related trait
  implementations. Extract auxiliary types when they represent their own
  concept or when a file grows hard to navigate. Use the modern module layout
  (`foo.rs` plus `foo/` submodules) and re-export from the parent module to
  keep public paths stable.
- Respect existing repository conventions: keep the copyright/SPDX header
  (`// Copyright (C) 2026 Diego Torréns Farias` and
  `// SPDX-License-Identifier: AGPL-3.0-or-later`) at the top of Rust files,
  keep `src/main.rs` as a thin entrypoint, and honor the architecture guards
  in `tests/architecture.rs`.

## Testing

- Test observable behavior through public APIs. **Do not test private
  methods directly** from unit tests, and do not widen visibility just to
  make something testable. If behavior is only reachable through a private
  helper, test it through the public entry point or refactor the design.
- Unit tests for a type live next to it in its separate test file.
- Integration tests go in `tests/` and exercise the public library or binary
  contract. Keep helpers local to the integration test file that uses them.
- When a new unit test file is added under `src/`, make sure the textual
  guards in `tests/architecture.rs` ignore test-only files.

## Code Quality

- Write concise, readable Rust: small functions, clear names, explicit
  types where they aid clarity, and no unnecessary indirection.
- Follow clean code practices and SOLID principles as adapted to Rust:
  single responsibility per module/type, composition over inheritance,
  enums for states, traits at genuine abstraction boundaries, and no
  premature generics or over-engineering.
- Handle errors with the existing error types and patterns instead of
  panicking in library code.
- Preferred Rust idioms: `foo.rs` + `foo/` instead of `foo/mod.rs` (except
  where `mod.rs` already groups a module), and no `pub` exposed solely for
  tests.

## Verification

Before considering a change complete, run and pass:

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
cargo audit --deny warnings
```

`cargo fmt` (without `--check`) may be used to apply formatting fixes.
Advisory exceptions must be documented in `.cargo/audit.toml`; never pass
loose `--ignore` flags. The same gates run in CI alongside `cargo check`,
coverage, MSRV, and license checks.
