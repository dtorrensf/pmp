<div align="center">
  <img src="pmp_app_icon.png" alt="PMP Logo" width="250" />
  <h1>🚀 PMP (Project Management Program)</h1>
  <p><strong>Manage your projects and tasks from the terminal with style and efficiency.</strong></p>

  [![License: AGPL 3.0](https://img.shields.io/badge/License-AGPL_3.0-blue.svg)](LICENSE)
  [![Rust](https://img.shields.io/badge/Rust-1.92%2B-orange.svg)](https://www.rust-lang.org/)
</div>

---

## 🌟 What is PMP?

**PMP** is a local, blazing-fast, keyboard-driven project manager for developers
and terminal lovers. It has a built-in **MCP (Model Context Protocol) server**
so AI assistants can read and update your projects and tasks.

- 🗂️ **Projects**: create, edit, and organize all your projects in one place.
- ✅ **Tasks**: priorities, statuses (Todo, InProgress, InReview, Done), dependencies and versions.
- 🔗 **AI Integration**: expose your data to AI assistants through `pmp mcp`, or send a task
  directly to an ACP agent from the TUI (`i`) or the CLI (`pmp task run`).
- 🤖 **ACP agents**: runs happen in isolated Git worktrees with a reviewable transcript; reopen a closed session from the history with `r`.
- 🔒 **Private**: everything is stored locally in SQLite.
- 🧊 **Versions**: follow version progress, freeze released versions into compacted
  summaries, and generate release notes.

---

## 🚀 Installation

Requires **Rust 1.92+** and a **C compiler** (for the bundled SQLite). Install with Cargo:

```bash
cargo install --git https://github.com/dtorrensf/pmp
```

Or build from a clone:

```bash
git clone https://github.com/dtorrensf/pmp.git
cd pmp
cargo build --release   # binary at target/release/pmp
```

See the [installation guide](https://diegotf.es/pmp-docs/get-started/installation/)
for details.

---

## 💻 Quick start

```bash
pmp                  # open the interactive TUI
pmp mcp              # start the MCP server (--project <id>, --read-only)
pmp agents setup     # configure an ACP agent profile
pmp task run 42      # run a task with an ACP agent without the TUI
pmp doctor           # check environment, database and agents
pmp --help           # list all subcommands
```

In the TUI, use the arrow keys to navigate, **Tab** to switch panels/statuses,
**?** for shortcuts and **i** to send the selected task to an agent.

---

## 📚 Documentation

Full documentation lives at **<https://diegotf.es/pmp-docs/>**:

- [Installation](https://diegotf.es/pmp-docs/get-started/installation/)
- [TUI guide](https://diegotf.es/pmp-docs/guides/tui/)
- [MCP server](https://diegotf.es/pmp-docs/mcp/server/)
- [Configuration](https://diegotf.es/pmp-docs/configuration/)
- [Appearance and accessibility](https://diegotf.es/pmp-docs/guides/appearance/)
- [Version compaction](https://diegotf.es/pmp-docs/guides/version-compaction/)
- [CLI reference](https://diegotf.es/pmp-docs/reference/cli/)

Detailed references in this repository:

- [docs/MCP-1.0.md](docs/MCP-1.0.md) — the public MCP 1.0 contract.
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — full `config.toml` and ACP reference.
- [docs/MIGRATION-1.0.md](docs/MIGRATION-1.0.md) — upgrading from PMP 0.6.x to 1.0.0.
- [`help.txt`](help.txt) — `pmp --help` output.

---

## 🤝 Contributing

PMP is a 100% **Open Source** project. Pull requests, suggestions and bug reports
are welcome: fork the project, create a feature branch, commit your changes and
open a Pull Request.

---

## 📜 License

Licensed under the **AGPL-3.0-or-later** license. See [`LICENSE`](LICENSE) and
[`NOTICE`](NOTICE).

Copyright © 2026 Diego Torréns Farias.

---
<div align="center">
  Made with ❤️ by the Open Source community.
</div>
