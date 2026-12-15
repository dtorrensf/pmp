<div align="center">
  <img src="pmp_app_icon.png" alt="PMP Logo" width="250" />
  <h1>🚀 PMP (Project Management Program)</h1>
  <p><strong>Manage your projects and tasks from the terminal with style and efficiency.</strong></p>

  [![License: AGPL 3.0](https://img.shields.io/badge/License-AGPL_3.0-blue.svg)](LICENSE)
  [![Rust](https://img.shields.io/badge/Rust-1.92%2B-orange.svg)](https://www.rust-lang.org/)
</div>

---

## 🌟 What is PMP?

**PMP** is a powerful project management tool designed for developers and terminal lovers. Gone are the days of context-switching between your code editor, the terminal, and a heavy web app to manage your tasks.

With PMP, you get a local, blazing-fast, keyboard-driven project manager powered by a built-in **MCP (Model Context Protocol) Server**.

### What is it for?

- 🗂️ **Organize Projects**: Create, edit, and keep track of all your projects in one place.
- ✅ **Task Management**: Create tasks, assign priorities, statuses (Todo, InProgress, Done), and dependencies between them.
- 🔗 **AI Integration**: Run the built-in MCP server to allow AI assistants to read and update your development status automatically.

---

## ✨ Key Features

- 🖥️ **Elegant TUI (Terminal User Interface)**: Built with `ratatui` for a premium visual experience in your console.
- ⚡ **Fast and Lightweight**: Written in Rust, it consumes minimal resources and responds instantly.
- 🧠 **Built-in MCP Server**: With a simple `pmp mcp` command, the app exposes your projects and tasks via the *Model Context Protocol*, making integration with AI and other modern tools seamless.
- 🔒 **Total Privacy**: All your data is stored locally using SQLite. Your data is yours alone!
- 🔗 **Task Dependencies**: Prevents moving tasks to "Done" if their dependencies haven't been resolved yet.
- 🏷️ **Versions**: Group a project's tasks into versions (for example `v0.2.0`), follow each version's progress, and mark it as released. Tasks and dependencies stay within their version.
- 🧊 **Version Compaction**: Freeze a released version into a summary snapshot; review it from the TUI, export it as Markdown with Mermaid charts, or generate release notes ready for a CHANGELOG or a GitHub Release.

---

## 📚 Documentation

- **[docs/MCP-1.0.md](docs/MCP-1.0.md)** — the public **MCP 1.0 contract**: transport, server capabilities, access policy (`--project` / `--read-only`), result envelope, domain model, the **39-tool catalog**, **resources**, **prompts**, **error codes**, limits and change notifications.
- **[docs/CONFIGURATION.md](docs/CONFIGURATION.md)** — **`config.toml`** full reference, precedence, environment variables, **ACP agent profiles** (`[agents.<name>]`), `pmp agents setup` / `pmp agents test`, supported agent catalog, permissions, agent runs, **`pmp doctor`**, shared-database locking, legacy `theme.toml`.
- **[docs/MIGRATION-1.0.md](docs/MIGRATION-1.0.md)** — **safe upgrade from PMP 0.6.x to 1.0.0**: backup, automatic pre-migration backup, schema migrations (V1→V8), `pmp snapshot`, `config.toml`, rollback.
- **[`help.txt`](help.txt)** — `pmp --help` output; every real subcommand (`mcp`, `agents`, `task`, `config`, `snapshot`, `doctor`, and the no-command TUI) is verified against the binary in tests.

---

## 🚀 Installation

Install the `pmp` binary with Cargo. You need:

- **Rust 1.92 or newer**. Edition 2024 needs 1.85, but the dependency tree raises the minimum to 1.92: ratatui 0.30 for the TUI, and rusqlite 0.43 with refinery 0.10 for the embedded SQLite and its migrations. The CI checks it with a pinned job. [rustup](https://rustup.rs/) is the usual way to get it.
- A **C compiler**, because `rusqlite` builds embedded SQLite: `build-essential` on Linux, Xcode Command Line Tools on macOS, and Visual Studio Build Tools on Windows.

`cargo install --git` uses your active toolchain and does **not** apply `rust-toolchain.toml`. The **1.98.1** pin is for contributors and CI.

### Install with Cargo

```bash
cargo install --git https://github.com/dtorrensf/pmp
```

That installs the `pmp` binary in `~/.cargo/bin`. If you installed Rust with rustup, that directory must be on your `PATH`.

> If `~/.cargo/bin` isn't on your `PATH` it will be necessary to add it.

There are no tags yet.

### Build from a clone (contributors)

```bash
git clone https://github.com/dtorrensf/pmp.git
cd pmp
cargo build --release
```

The binary is `target/release/pmp`.

---

## 💻 How to Use

Using PMP is as simple as typing a command.

### Terminal Interface (TUI)

To open the interactive interface, simply run:

```bash
pmp
```

Use the **arrow keys** to navigate, **Tab** to change statuses or jump between panels, and follow the on-screen keyboard shortcuts to manage your projects. Press **?** on any screen to see the full list of shortcuts.

### Projects and workspaces

Every project can optionally be bound to a directory: the checkout or workspace
the project describes. Set it in the last field of the project form, or through
`create_project` / `update_project` with `working_dir`; the project dashboard
shows it above the description. When you create a project, the field is
prefilled with the directory `pmp` was started from, which is usually the
checkout itself; editing a project always shows its saved value. The path must
be absolute and is normalized
(`/srv/repo/../repo` becomes `/srv/repo`), and an empty value clears it.
Projects without one keep working normally: only flows that operate on the
filesystem, such as launching an ACP agent, require it.

### Sending a task to an agent

From a version's task list, select a task and press **i**. PMP checks that the
task is not done, that every dependency is finished and that the project's
working directory is a clean Git repository with at least one commit (see
[Git worktrees for agent runs](#git-worktrees-for-agent-runs)). If anything is
missing it explains why and launches nothing. It then creates an isolated
worktree for the run, starts the configured ACP agent inside it with the same
implementation prompt the MCP `implement-task` prompt renders, marks the task
**in progress** and opens the agent detail so the streamed output is readable
while the turn runs. The compact line above the footer stays as a status summary
and advertises the **a** shortcut to reopen the panel.

#### Git worktrees for agent runs

Agents never work in your checkout. Before each run, PMP requires that the
project's working directory belongs to a Git repository, that it has at least
one commit and that it has **no uncommitted or untracked changes**: those files
would not exist in the new worktree, so the run is refused with the list of
files and the steps to fix it (`git init`, commit, or stash). It then creates,
from the current `HEAD`:

- a branch `pmp/task-<task id>-run-<run id>`, unique per run;
- a worktree at `<data dir>/worktrees/run-<run id>`, outside the checkout.

The agent's working directory is that worktree. The project's `working_dir`
setting is not changed, and your checkout is not touched by the agent. A
worktree contains what Git tracks: ignored files such as `.env` or
`node_modules` are not copied, so commit or copy whatever the agent needs first.

Review is explicit. When the run finishes, fails or is cancelled, PMP keeps the
worktree and its branch, and nothing is merged or deleted:

1. Read the agent's work in the panel's **History** tab (the selected run shows
   its worktree, branch, base commit and state), or with
   `git -C <repository> log <base>..<branch>` and `git diff`.
2. Merge or cherry-pick the commits yourself if you want them, for example
   `git merge pmp/task-42-run-7`.
3. Clean up when you are done. In the History tab press **c**, then **y** to
   remove the worktree (the branch and its commits stay). **b** also deletes the
   branch. From the command line: `pmp task cleanup <run id>`.

Cleanup asks for more confirmation when it would lose something: a worktree with
uncommitted changes needs a second **y** (`--discard-changes` on the CLI), and a
branch with commits your checkout does not contain is kept unless you confirm
deleting it (`--discard-commits`). A run still in progress cannot be cleaned up.
If a launch fails before the agent does any work, its empty worktree and branch
are removed automatically. `pmp doctor` lists stale or orphaned worktrees and
metadata that no longer match Git.

PMP runs one agent at a time in the TUI. Each run still gets its own worktree,
so concurrent runs can be added later without sharing files.

After the session exists, PMP reads the models the agent announces
(`configOptions`, category `model`). If there is more than one and the profile
has no `model`, a picker offers **Agent default** and every announced model
before the first prompt; the choice is kept for follow-ups and recorded in the
run history. A profile `model` or `pmp task run --model <id>` skips the picker.

The ACP `session/new` request also injects a `pmp` MCP server: the same `pmp`
executable, the same SQLite database and `--project <id>`, so the agent can
read dependencies, add progress notes and update the task through the official
tools without touching `pmp.db` directly. The initial prompt names the
`project_id`, `version_id` and `task_id` and tells the agent to use that server.
While the turn runs, the TUI re-reads the shared store on agent activity, so
notes and status changes appear without a second writer; PMP only adds its own
closing note when the run ends.

The session survives the end of a turn: when the agent answers, the panel goes
to **waiting reply** and you can keep the conversation. Press **i** to write a
follow-up; **Enter** sends it immediately when the session is idle or queues it
while the agent is still working, and PMP sends the queue in order as each turn
ends. **Ctrl+x** asks the agent to stop the current turn without closing the
session, and **Ctrl+d** closes it explicitly from the panel or from the status
strip (PMP cancels a running turn, reaps the process and writes the closing
note once). A session that finishes a turn and waits for a reply closes itself
after **120 s idle** by default; set `[agent] idle_timeout_secs` to change it or
to `0` to disable it. Any typed draft or a focused composer pauses the
countdown and resumes it with the time that was left, **o** keeps that wait
open, and sending a follow-up cancels it. The
strip shows the remaining time. If you start another task while the session is
waiting, PMP asks before closing it and continuing; a session that is still
running a turn is never closed behind your back. The status strip and the panel
distinguish *starting*, *running*, *waiting permission*, *waiting reply*,
*cancelling* and the closed session, and closing an idle session keeps its
worktree and branch for review.

The injected MCP server refuses `done` for the task the agent is implementing
(`completion_requires_user`): the final validation is yours, so the agent
leaves it `in_progress` after its own checks. Marking it done from the TUI
closes the task's session first (quietly if it waits for a reply, after a
confirmation that explains the cancellation if a turn is still running). An
external MCP writer keeps the normal `done` rules, but gets
`task_has_active_run` while PMP manages that task, without closing anything.
The closing note is written **once, when the session closes**, and keeps
only the agent's text, never your prompts. It is compacted to **1–2 KiB** under
predictable headings (`Result`, `Changes`, `Verification`, `Next`) from the
`pmp-summary` block the prompt asks the agent to end with, and it names the run
and its transcript. If the agent does not send that block, PMP falls back to
its last paragraph. The full conversation stays in the JSONL transcript, and
permission decisions are recorded there instead of as task notes. The agent
profiles come from
`[agents.<name>]`; with more than one configured, a picker asks which one to
use. `pmp agents setup` creates a profile and `pmp agents test` verifies it;
see [Configuring ACP agents](#configuring-acp-agents).

Press **a** on a task to open its agent detail: a **full screen** with a
breadcrumb of the task and four tabs —**Output**, **Plan**, **Tools** and
**History**— that opens automatically when a run starts. **Esc** returns to the
previous screen without stopping the agent and keeps an unsent follow-up draft
for the next time you open it. The History tab also shows the selected run's
worktree, branch, base commit and state; **c** starts its cleanup (see
[Git worktrees](#git-worktrees-for-agent-runs)). **Tab** (or **←/→**) cycles
through the tabs and **1–4** selects one directly.

Output is a conversation attributed per participant, not one text blob: **PMP**
(the implementation brief), **AGENT** (answers), **AGENT · THINKING** (the
agent's reasoning), **YOU** (your follow-ups) and **SYSTEM** (turn, permission
and session events) each get a label, a marker and their own style. The labels
and spacing keep them apart without relying on color, so **NO_COLOR** and
**PMP_ASCII** stay readable, and long PMP briefs are collapsed to their first
lines and a count. Live updates and saved JSONL transcripts use the same
representation. The agent's thinking is **hidden by default**: a compact line
counts the hidden blocks and **t** shows or hides them (the legend reads
`t thinking` / `t hide thinking`); when visible, its body renders muted and
italic so it never reads like an answer. The filter is view-only —the JSONL
transcript and the closing note keep every block. The conversation wraps long
lines, follows the tail of the visible text while new updates arrive and
pauses when you scroll with **↑/↓** or **PageUp/PageDown**; **End** resumes
following. The composer sits below the
conversation, shows its focus, draft and queue state, and **i** focuses it:
**Enter** sends the follow-up (queued while the agent works). The **History**
tab lists every saved session: **↑/↓** selects one, **Enter** loads its
complete transcript into Output and **l** returns to the live session.
**Ctrl+x** cancels the live turn and **Ctrl+d** closes the live session.

Each session is also recorded in the `agent_runs` table: profile, ACP session,
status (`running`, `finished`, `failed`, `cancelled`), start and end times, stop
reason, a one-line summary, and its workspace: the repository, worktree path,
branch, base commit and cleanup state (`active`, `retained`, `removed`,
`branch_removed`). The conversation is written as versioned JSONL
to `<data dir>/runs/<run id>.jsonl` (the directory is created with restrictive
permissions), so SQLite stays small. Every line carries `v`, `run_id`, `turn`,
`ts`, `actor` (`pmp`, `user`, `agent` or `system`), `type` and its `payload`:
the initial prompt, your follow-ups, the agent's `session/update`
notifications, permission decisions, turn boundaries and the session close all
live in one file,
with the profile's secret `env` values redacted. Transcripts written by older
releases (bare `session/update` lines) are still read. The closing note is added
to the task in the same transaction that closes the run, and the history is
available through the MCP tool `list_agent_runs`.

### Assisting a form with an agent

The project, version and task forms have an **Assist** action
(**Ctrl+a**). It opens a conversation over the form without closing or
rebuilding it: the draft is sent as context together with the project or
version it belongs to, the constraints of the form and, for tasks, the
Context/Requirements/Benefits sections, priority and available dependencies.
The form keeps every manual edit if you cancel with **Esc**.

The agent runs through the same `[agents.<name>]` profiles, in the project
directory (or the directory PMP was started from when creating the first
project) and with the same model picker as a run. This session deliberately
gets **no PMP MCP server**: the assistant cannot create or modify records and
never writes to the database.

A proposal must be a structured `pmp-proposal` JSON block. PMP parses it,
validates it with the same rules as the normal forms (names, text sizes,
working directory, version status, task priority and dependencies) and shows
the fields it would overwrite. Only **Ctrl+y** copies the accepted values into
the form; a malformed or empty proposal stays in the conversation with the
error, so you can ask for a correction. Afterwards you keep editing normally
and save with **Ctrl+S** through the usual use case; the agent never saves for
you. Conversation errors and **Esc** cancel without touching the draft.

### Running a task from the command line

The same implementation flow is available without the TUI:

```bash
pmp task run 42 --agent claude              # readable progress on stdout
pmp task run 42 --agent codex --json        # one JSON object per line
pmp task run 42 --agent claude --allow-permissions
pmp task run 42 --agent claude --model opus     # override the model for this run
pmp task runs 42                            # runs of a task, with their worktrees
pmp task cleanup 7                          # remove a finished run's worktree
pmp task cleanup 7 --delete-branch --discard-commits
```

The command validates the task, its dependencies and the project's working
directory exactly like the TUI, creates the run's isolated worktree, launches
the agent in it with the project-scoped `pmp` MCP server and the shared prompt,
and records the turn in `agent_runs` with its JSONL transcript and closing note.
`start` and `finish` print the worktree, branch and base commit, and the
commands to review and clean up the run. Cleanup exits with `3` when a
confirmation flag is needed; nothing is removed until you pass it. A headless run is
single-turn: the session closes when the turn ends (or on Ctrl+C), which is
when the run is finished and the note is written. Exit code `0` means the agent
ended its turn; `1` means the session failed or was cancelled; `2` means bad
usage, an unknown profile or a task that cannot be started.

A headless run has no one to answer permission dialogs, so it denies them by
default. `--allow-permissions` answers every request with "allow once"; only use
it in a workspace where the agent is allowed to act without review.

With `--json`, stdout carries only JSON lines. The events are `start`, `update`
(streamed text), `plan`, `tool`, `permission`, `finish`, `error` and `cancelling` (on Ctrl+C); the
`finish` object names the persisted `run_id`, status, stop reason and summary.
Text mode writes the same progress in a readable form and keeps errors on
stderr.

### Configuration

All settings live in one optional file, `~/.config/pmp/config.toml` (under
`$XDG_CONFIG_HOME` when set). Full reference:
**[docs/CONFIGURATION.md](docs/CONFIGURATION.md)**.

```toml
[appearance]
palette = "bright"   # default | bright
colors = true        # false keeps shapes and bold only
ascii = false        # ASCII glyph fallback
reduced_motion = false

[appearance.tokens]  # per-token color overrides
accent = "#7aa2f7"

[database]
busy_timeout_ms = 2000
retry_attempts = 5
retry_base_delay_ms = 10
retry_max_delay_ms = 250

[mcp]
timeout_secs = 30    # deadline for one MCP repository operation

[agent]
idle_timeout_secs = 120  # close a finished session after this idle time; 0 = off

[logging]
level = "warn"       # trace | debug | info | warn | error
file = "pmp.log"     # relative to the logs directory; empty disables it

[agents.claude]      # profiles the ACP client can launch
command = "claude-agent-acp"
env = { ANTHROPIC_API_KEY = "..." }   # optional; hidden from pmp config
model = "sonnet-4.5"                  # optional default model
```

Precedence, lowest to highest: built-in defaults, the legacy `theme.toml`, this
file and, finally, the environment. PMP reads all of it once at startup and
injects the resolved values, so the TUI, the MCP server and the repository never
read the environment themselves. A missing file is normal; a malformed file or
an invalid value is logged and replaced by the previous layer, never fatal. A
zero or negative timeout, an out-of-range retry count, an unknown log level or
an agent profile without a `command` all fall back safely.

#### Inspecting and editing the configuration

`pmp config` reads and writes the same `config.toml` without starting the TUI
or the MCP server:

```bash
pmp config path                       # ~/.config/pmp/config.toml
pmp config list                       # effective values and their source layer
pmp config get logging.level          # debug (config.toml)
pmp config get appearance             # every appearance value
pmp config set logging.level debug    # edit, preserving comments and format
pmp config set agents.claude.command claude-code-acp
pmp config set agents.claude.args '["--stdio"]'
pmp config reset appearance.tokens    # remove one section
```

`list` and `get` show whether each value comes from the defaults,
`config.toml`, the legacy `theme.toml` or an environment variable. `set`
validates with the same rules as the parser (known palettes and tokens, valid
colors, positive integers, valid log levels, `1..=100` retry attempts) and
refuses to rewrite a malformed file. Agent profile `env` tables contain
credentials: they are hidden as `N variable(s) (hidden)` and cannot be edited
through this command; edit `config.toml` directly for those.

#### Configuring ACP agents

Full ACP configuration reference (profile schema, secrets, agent catalog,
permissions, what PMP sends an agent, agent runs):
**[docs/CONFIGURATION.md](docs/CONFIGURATION.md)**.

`pmp agents setup` creates or updates one `[agents.<name>]` profile from a
catalog versioned with the binary. Run it with no arguments for an interactive
assistant, or pass flags for scripts and dotfiles:

```bash
pmp agents setup                                   # interactive assistant
pmp agents setup --agent codex                     # skip the agent menu
pmp agents setup --agent antigravity --yes         # write without asking
pmp agents setup --agent codex --dry-run           # show the TOML, write nothing
pmp agents setup --agent custom --name reviewer \
  --command /usr/local/bin/reviewer --args '["--acp"]' --yes
```

| Agent | `--agent` | Command and args | Install |
| --- | --- | --- | --- |
| Claude Agent | `claude` | `claude-agent-acp` | `npm install -g @agentclientprotocol/claude-agent-acp` |
| Codex | `codex` | `codex-acp` | `npm install -g @agentclientprotocol/codex-acp` |
| Antigravity CLI | `antigravity` | `agy acp` | <https://antigravity.google/docs/cli/overview> |
| GitHub Copilot | `copilot` | `copilot --acp` | `npm install -g @github/copilot` |
| Cursor | `cursor` | `cursor-agent acp` | <https://cursor.com/docs/cli/acp> |
| OpenCode | `opencode` | `opencode acp` | <https://opencode.ai/docs> |
| Pi | `pi` | `pi-acp` (needs `pi` in `PATH`) | `npm install -g pi-acp` |

Agents outside this built-in list still work with a manual `[agents.<name>]`
profile: `pmp agents test`, `pmp doctor` and the TUI read profiles from
`config.toml`, not from the catalog. For example, a hand-written
`[agents.gemini]` profile keeps working after the catalog change.

The assistant shows which agents are installed, already configured, configured
without the executable or missing, and prints the official install instructions
for a missing one (it never installs anything). It proposes the catalog id, or
the existing profile name, so repeating the command does not duplicate a
profile. Interactive runs print the resulting TOML and ask before writing;
`--yes` writes without asking and overwrites the `command` and `args` of an
existing profile while preserving its `env` and the file's comments. It never
asks for tokens, never accepts secrets as arguments and never prints or edits
the values of an `env` table.

After an effective write, setup runs the same handshake as `pmp agents test`
(interactive runs ask first; `--dry-run` never verifies). A failed check reports
the problem but keeps the saved profile, so an agent that still needs
authentication can be configured and verified later. Without a terminal, setup
requires `--agent` and `--yes` to write (or `--dry-run` to preview);
`--command` and `--args` are only valid with `--agent custom`.

`pmp agents test [profile]` launches one profile (or every configured one),
performs the ACP `initialize` handshake with a 15 s deadline, prints the agent
name, version, protocol version and available authentication methods, and exits
`1` if any profile fails. The process is always closed and killed after the
grace period, so a hung agent leaves no child behind. Messages never include the
values of the profile's `env` table.

| Symptom | What to do |
| --- | --- |
| `was not found in PATH` | Install the agent (the message includes the catalog command) or fix `command` in the profile. |
| `timed out` or `closed during the handshake` | Check that the command starts an ACP server over stdio and run it once outside PMP to see its output. |
| Authentication problem | Run the agent once to log in, or set its API key in the profile's `env` by editing `config.toml`. |
| `speaks ACP vN` | The agent's protocol version is incompatible with this PMP release. |
| `invalid ... response` | The command is not an ACP server; check that ACP mode is enabled (for example `--acp` or `acp`). |

#### Appearance and environment

PMP uses the terminal's own ANSI palette, so it adapts to light and dark themes without extra configuration. The appearance values can also come from the environment, which wins over the file:

| Variable | Effect |
| --- | --- |
| `NO_COLOR` | When set to a non-empty value, colors are disabled and only shapes and bold text are used. |
| `PMP_THEME` | Selects a built-in palette: `default` or `bright` (the high-contrast ANSI variants). Unknown names fall back to `default`. |
| `PMP_ASCII` | When set to a non-empty value, the ASCII glyph set replaces the Unicode one, for terminals without Unicode support. |
| `PMP_REDUCED_MOTION` | When set to a non-empty value other than `0`, turns off animations: gauges and bars jump to their value, the in-progress spinner stays still, and toasts appear without sliding. |

```bash
NO_COLOR=1 pmp        # monochrome
PMP_THEME=bright pmp  # high contrast
PMP_ASCII=1 pmp        # ASCII glyphs
PMP_REDUCED_MOTION=1 pmp  # no animations
```

#### Logs

The TUI and `pmp mcp` write one JSON object per line to
`~/.local/share/pmp/logs/pmp.log`. Logs never go to stdout or stderr: those
streams carry the MCP protocol or the TUI screen, so writing there would corrupt
them. The file rotates to `pmp.log.1` when it reaches 4 MiB; `pmp doctor`
reports its path and whether it can be written.

`[logging] level` sets the verbosity and `[logging] file` changes the name
(relative to the logs directory, or an absolute path). `PMP_LOG` and
`PMP_LOG_FILE` override both. An invalid level falls back to `warn`; an empty
file name disables file logging; a log file that cannot be opened never stops
PMP, it just runs without logs.

#### Legacy theme file

`~/.config/pmp/theme.toml` keeps working: its palette is the base and its
`[colors]` overrides are merged below `[appearance.tokens]` from
`config.toml`. To keep a custom palette only for colors, you can still use it:

```toml
palette = "bright"

[colors]
accent = "#7aa2f7"
muted = "dark gray"
```

`palette` accepts `default` or `bright`. Each key in `[colors]` (or
`[appearance.tokens]`) is a semantic token such as `bg`, `text`, `muted`,
`accent`, `success`, `warning`, `danger`, `selection_bg`, `status_done` or
`priority_high`. Colors can be names (such as `dark gray`) or hex values
(`#rrggbb`). `PMP_THEME` takes precedence over both files' palettes. A missing or
malformed file, unknown token names and invalid colors never stop PMP: the
previous layer's values are kept.

### Diagnostics

`pmp doctor` prints what PMP resolved and what it can reach. Its `worktrees`
section reports runs whose worktree or branch no longer matches Git, worktrees
that Git does not know, and directories under `<data dir>/worktrees/` that no run
tracks:

```text
$ pmp doctor
pmp doctor 1.0.0

environment
  ok    version: 1.0.0
  ok    platform: linux x86_64
  ok    executable: /usr/bin/pmp

configuration
  ok    config: /home/you/.config/pmp/config.toml
  ok    data: /home/you/.local/share/pmp
  ok    logs: /home/you/.local/share/pmp/logs
  ok    database: /home/you/.local/share/pmp/pmp.db

database
  ok    pmp.db: /home/you/.local/share/pmp/pmp.db (48.0 KiB)
  ok    journal mode: wal (expected wal)
  ok    schema version: 8
  ok    busy timeout: 2000 ms (configured), 5 attempts, 10–250 ms backoff

permissions
  ok    data directory: writable
  ok    logs directory: writable
  ok    config directory: writable

agents
  fail  claude: claude-agent-acp not found in PATH; install it, then run 'pmp agents test claude'

logging
  ok    level: warn (override with PMP_LOG)
  ok    file: /home/you/.local/share/pmp/logs/pmp.log

summary: 15 ok, 0 warn, 1 fail
```

The command only inspects: it does not migrate the database or write logs (the
permission checks create and remove a probe file, and the directories themselves
when missing). It exits `1` when a check fails (an unwritable directory, a broken database, a
missing agent binary) and `0` otherwise, so it can gate scripts. A missing
database or log file is a warning: PMP creates them on first start.

### MCP Server

If you want to integrate PMP with LLM-based assistants or other MCP-compatible applications, run:

```bash
pmp mcp
```

The server will start and interact smoothly with your environment.

A server can be restricted before it starts:

```bash
pmp mcp --project 3            # tools, resources and prompts only see project #3
pmp mcp --read-only            # hide and reject every mutating tool
pmp mcp --project 3 --read-only
```

`--project` narrows `list_projects` and every tool, resource and prompt to that
project. Records from other projects are reported as `not_found`, exactly like
missing ones, and `create_project` is not offered. `--read-only` removes the
mutating tools from `tools/list` and rejects a direct call with the `read_only`
error code, so the client can explain why nothing changed. `pmp mcp --help`
prints the accepted flags.

The server advertises `resources.listChanged` and `resources.subscribe`. After
every successful project, version, task, note, dependency or summary change it
sends `notifications/resources/list_changed`, plus
`notifications/resources/updated` for the resource URIs the client subscribed
to. Legacy clients subscribe with `resources/subscribe`; clients on protocol
`2026-07-28` open a `subscriptions/listen` stream with the URI filter and get
the same notifications tagged with their subscription id. This keeps a
listening client in sync while it works through the tools.

**MCP 1.0 contract.** PMP 1.0.0 freezes its MCP surface: **39 tools** with
full JSON Schemas, `annotations` (`readOnlyHint`/`destructiveHint`/
`idempotentHint`/`openWorldHint=false`), `outputSchema` + `structuredContent`,
**1 resource + 8 templates** (`pmp://…`), **4 prompts**
(`implement-task`, `plan-version`, `review-version`, `release-notes`), and a
stable **error-code taxonomy**. `tools/list`, `resources/list`,
`resources/templates/list` and `prompts/list` always give the live truth.
The complete catalog is in **[docs/MCP-1.0.md](docs/MCP-1.0.md)**; contract
tests pin it.

#### Shared database and locking

The TUI, the MCP server and agents launched through ACP share one SQLite file
(`pmp.db` in the PMP data directory). PMP opens it in WAL mode and configures a
`busy_timeout`, so a write waits for the lock instead of failing; when the wait
is not enough, transient lock errors are retried with a bounded exponential
backoff, and compound writes run inside `BEGIN IMMEDIATE`. Only a lock that
outlasts the whole budget surfaces as the retryable `db_busy` error. The
`[database]` section tunes the policy, and these environment variables override
it:

| Variable | Default | Effect |
| --- | --- | --- |
| `PMP_DB_BUSY_TIMEOUT_MS` | `2000` | How long SQLite waits for a lock before reporting it as busy. |
| `PMP_DB_RETRY_ATTEMPTS` | `5` | Total attempts per operation, counting the first one. |
| `PMP_DB_RETRY_BASE_DELAY_MS` | `10` | Delay before the first retry; it doubles on every subsequent attempt. |
| `PMP_DB_RETRY_MAX_DELAY_MS` | `250` | Ceiling for the backoff between retries. |
| `PMP_MCP_TIMEOUT_SECS` | `30` | Deadline for one MCP repository operation. |

Invalid values are ignored and the configured (or default) value is kept, so a
typo never prevents the store from opening or the server from starting.

#### Backups before migrations

Before applying pending schema migrations, PMP copies the database to
`backups/` next to `pmp.db` (`pmp-pre-migration-schema-<from>-to-<to>-<time>.db`).
If a migration fails, that copy is restored automatically and the error names
the backup path. A brand-new database has nothing to protect, so it is not
backed up, and a restart on an up-to-date schema creates no extra copies.

#### Portable snapshots

`pmp snapshot` exports and imports the whole store as one versioned JSON file,
without starting the TUI or the MCP server:

```bash
pmp snapshot export                                    # <data dir>/exports/pmp-snapshot-<time>.json
pmp snapshot export --output ~/backups/pmp.json        # explicit destination
pmp snapshot import ~/backups/pmp.json                 # only into an empty store
pmp snapshot import ~/backups/pmp.json --replace       # overwrite the current store
```

The document records its `schema` and `schema_version`; a file written by a
newer PMP is rejected instead of silently losing fields. Ids are preserved, so
dependencies, notes and per-version summaries keep their links. Validation
checks every reference (tasks to versions and projects, notes to tasks,
dependencies within one version and without cycles) before writing, and the
import runs in one transaction: a rejected file changes nothing.

#### Release notes

`pmp release-notes` renders a clean Markdown document for a version from its
live tasks and its compacted summary, without starting the TUI or the MCP
server:

```bash
pmp release-notes 7                      # Markdown on stdout
pmp release-notes 7 --output notes.md    # write it to a file
pmp release-notes 7 --summary 12         # base it on a specific summary
```

It merges the frozen changes of the summary chain with the live tasks, so the
metrics cover the whole version, and ends with a Changelog entry ready for
`CHANGELOG.md`. The MCP tool `export_release_notes` writes the same document
inside PMP's exports folder.

### Upgrading from PMP 0.6.x

PMP 1.0.0 opens 0.6.x databases and migrates them safely: stop PMP; back up
`~/.local/share/pmp/pmp.db` (and `~/.config/pmp`); `pmp snapshot export`;
install 1.0.0; first start applies pending **schema migrations** (0.6.0 →
schema 6, 0.6.1 → schema 7, **1.0.0 → schema 8**) after writing an automatic
**backup** to `backups/` and restores it if a migration fails; verify with
`pmp doctor`. Schema 8 can't be read by 0.6.x. Full guide incl. rollback:
**[docs/MIGRATION-1.0.md](docs/MIGRATION-1.0.md)**. (The automatic backup and
`pmp snapshot` are complementary: file backup vs portable JSON.)

### Error codes

Every failure carries a stable code, shared by the TUI (as the error toast) and
the MCP server (as the `code` field of the error data). A client can react to
the code instead of matching message text:

| Code | Retryable | Meaning |
|---|---|---|
| `not_found` | no | The record does not exist or is not visible to this server. |
| `read_only` | no | The MCP server runs with `--read-only`; the tool was rejected. |
| `project_scope` | no | A project-scoped server cannot create a new project. |
| `validation` | no | Input rejected: blank name, oversized text, wrong relationship. |
| `duplicate_name` | no | Another record already uses that name in the same scope. |
| `dependency_blocked` | no | The task has incomplete dependencies; `blockers` lists their ids. |
| `dependency_cycle` | no | The dependency edge would close a cycle. |
| `invalid_transition` | no | The state change is not allowed (for example, moving a task that has edges). |
| `confirmation_required` | no | A destructive change would remove active work or dependents; `blockers` lists them. Retry with `confirm: true`. |
| `no_ready_task` | no | `claim_next_task`: no todo task with every dependency done matches; nothing changed. |
| `completion_requires_user` | no | An injected ACP agent tried to mark its own task done; it stays in progress and the user validates. |
| `task_has_active_run` | no | An external writer tried to mark done a task with a running PMP ACP session; nothing changed. |
| `db_busy` | yes | The store is locked; retrying later may succeed. |
| `agent_unavailable` | yes | The configured agent could not be started. |
| `agent_failed` | no | The agent started but the session failed. |
| `internal` | no | Unexpected failure. Details are logged, never sent to clients. |

Codes never change meaning; new failures get new codes. The shared `ErrorInfo`
carries `{ code, message, retryable, blockers? }`. MCP **tool** failures stay
inside the result (`isError: true`, text + JSON); `db_busy`, `internal`,
`project_scope` and malformed arguments are protocol-level JSON-RPC errors
with `data.code`. `read_only` (this MCP server runs `--read-only`) and
`project_scope` are MCP-layer codes. On a `--project` server, out-of-scope
records are reported exactly like `not_found`. `agent_unavailable` /
`agent_failed` come from the ACP client (`pmp task run`, TUI), and
`pmp task run --json` emits the same `code` strings. Full per-tool detail,
layering and retry guidance: [docs/MCP-1.0.md → Error codes](docs/MCP-1.0.md#error-codes).

### Command-line options

```bash
pmp              # Start the interactive TUI
pmp mcp          # Start the MCP server (--project <id>, --read-only)
pmp agents       # Configure and verify ACP agents (setup, test)
pmp task         # Run a task with an ACP agent without the TUI
pmp config       # Inspect or edit config.toml without starting the app
pmp snapshot     # Export or import a portable JSON snapshot of the whole store
pmp doctor       # Print environment and database diagnostics
pmp --version    # Print version (also -v)
pmp --help       # Print help (also -h)
```

---

## 🤝 Contributing

PMP is a 100% **Open Source** project! We love receiving pull requests, suggestions, and bug reports.

1. Fork the project.
2. Create your feature branch (`git checkout -b feature/NewFeature`).
3. Commit your changes (`git commit -m 'Add New Feature'`).
4. Push to the branch (`git push origin feature/NewFeature`).
5. Open a Pull Request.

---

## 📜 License

This project is licensed under the **AGPL-3.0-or-later** license. This means you are free to use, modify, and distribute the software, provided that any derivative works or modified network services maintain the same license and are open source.

Copyright © 2026 Diego Torréns Farias.

See the [`LICENSE`](LICENSE) file for more details, and [`NOTICE`](NOTICE) for the full copyright notice.

---
<div align="center">
  Made with ❤️ by the Open Source community.
</div>
