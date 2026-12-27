# PMP 1.0.0 configuration

PMP needs **no configuration to start**: every file below is optional, missing
values fall back to built-in defaults, a malformed file or invalid value is
logged and replaced by the previous layer, **never fatal**, and PMP still
starts. This guide covers `config.toml`, the ACP agent profiles inside it,
precedence, environment overrides, secrets, and the shared database policy.

See also: [MCP contract](MCP-1.0.md) · [Migration from 0.6.x](MIGRATION-1.0.md).

- [Where files live](#where-files-live)
- [`config.toml` reference](#configtoml-reference)
- [Precedence](#precedence)
- [Environment variables](#environment-variables)
- [`pmp config`](#pmp-config)
- [ACP agent profiles](#acp-agent-profiles)
  - [Profile schema](#profile-schema)
  - [Secrets](#secrets)
  - [`pmp agents setup`](#pmp-agents-setup)
  - [Supported agent catalog](#supported-agent-catalog)
  - [`pmp agents test`](#pmp-agents-test)
  - [What PMP sends an agent (ACP)](#what-pmp-sends-an-agent-acp)
  - [Permissions](#permissions)
  - [Agent runs](#agent-runs)
- [External editor (`E`)](#external-editor-e)
- [`pmp doctor`](#pmp-doctor)
- [Shared database and locking](#shared-database-and-locking)
- [Legacy `theme.toml`](#legacy-themetoml)
- [Logs](#logs)

---

## Where files live

| File | Purpose |
|---|---|
| `~/.config/pmp/config.toml` | everything below; `$XDG_CONFIG_HOME/pmp/config.toml` when `XDG_CONFIG_HOME` is set on any platform, otherwise the platform config dir (`~/Library/Application Support/pmp/config.toml` on macOS, `%APPDATA%\pmp\config.toml` on Windows). `pmp config path` prints it. |
| `~/.config/pmp/theme.toml` | legacy palette file, still honored below `config.toml`. |
| `~/.local/share/pmp/` | data dir: `$PMP_DATA_DIR` when set; otherwise the platform data dir joined with `pmp` (`$XDG_DATA_HOME/pmp` on Linux, `~/Library/Application Support/pmp` on macOS, `%APPDATA%\pmp` on Windows). Holds `pmp.db`, `backups/`, `exports/`, `update-check.json`, `runs/`, `worktrees/`, `logs/`. |
| `~/.local/share/pmp/pmp.db` | shared SQLite store (WAL). Never edit directly; use MCP/tools. |
| `~/.local/share/pmp/backups/` | automatic pre-migration backups; snapshot default output is `exports/`. |
| `~/.local/share/pmp/runs/` | per-session JSONL transcripts (`<run id>.jsonl`, versioned envelopes), restrictive permissions. |
| `~/.local/share/pmp/worktrees/` | one Git worktree per agent run (`run-<run id>`), created from the project checkout's HEAD. Kept after the run for review; removed only by `pmp task cleanup` or the TUI. Never inside a project checkout. |
| `~/.local/share/pmp/logs/` | `pmp.log` (+ `pmp.log.1`, rotates at 4 MiB). |

Paths are resolved once at startup from `PMP_DATA_DIR` and the platform
configuration/data directories; components never re-read the environment.
`pmp` creates the data directory on first start.

---

## `config.toml` reference

A complete file with defaults shown:

```toml
# ~/.config/pmp/config.toml

[appearance]
palette = "default"      # "default" | "bright"
colors = true            # false keeps shapes and bold only (monochrome)
ascii = false            # ASCII glyph fallback
reduced_motion = false   # no animations

[appearance.tokens]      # per-token color overrides (names or #rrggbb)
# accent = "#7aa2f7"
# bg = "dark gray"
# muted = "..."
# success / warning / danger / selection_bg / status_done / status_in_review / priority_high ...
# unknown token names and invalid colors are ignored (previous layer kept)

[database]
busy_timeout_ms = 2000   # SQLite busy timeout; >0
retry_attempts = 5       # total attempts incl. first; 1..=100
retry_base_delay_ms = 10 # first retry delay; doubles each retry; >0
retry_max_delay_ms = 250 # backoff ceiling; >0

[mcp]
timeout_secs = 30        # deadline for ONE MCP repository operation; >0

[editor]                 # external editor for the TUI E shortcut
command = "nvim"         # executable or path; optional args array
args = ["-f"]            # optional; passed before the directory

[agent]
idle_timeout_secs = 120  # close a finished session after this idle time; 0 = off

[logging]
level = "warn"           # trace | debug | info | warn | error (case-insens.)
file = "pmp.log"         # relative to logs dir, or absolute; "" disables

# ACP agent profiles; see "ACP agent profiles"
[agents.claude]
command = "claude-agent-acp"     # required; non-empty; binary or path
args = []                        # optional TOML array of strings
env = { ANTHROPIC_API_KEY = "…" } # optional; CREDENTIALS; hidden from pmp config
model = "sonnet-4.5"             # optional default model
```

### Section reference

| Key | Type | Default | Notes |
|---|---|---|---|
| `appearance.palette` | string | built-in | `default` or `bright`; unknown → default; `PMP_THEME` wins. |
| `appearance.colors` | bool | `true` | `NO_COLOR` (non-empty) forces off. |
| `appearance.ascii` | bool | `false` | `PMP_ASCII` wins. |
| `appearance.reduced_motion` | bool | `false` | `PMP_REDUCED_MOTION` wins (`0` = off). |
| `appearance.tokens.<token>` | string | — | semantic tokens: `bg text muted accent success warning danger selection_bg status_todo status_in_progress status_in_review status_done priority_high …`; color names or `#rrggbb`. |
| `database.busy_timeout_ms` | u64 | `2000` | `0` → default. `PMP_DB_BUSY_TIMEOUT_MS`. |
| `database.retry_attempts` | u32 | `5` | `1..=100`, else default. `PMP_DB_RETRY_ATTEMPTS`. |
| `database.retry_base_delay_ms` | u64 | `10` | `0` → default. `PMP_DB_RETRY_BASE_DELAY_MS`. |
| `database.retry_max_delay_ms` | u64 | `250` | `0` → default. `PMP_DB_RETRY_MAX_DELAY_MS`. |
| `mcp.timeout_secs` | u64 | `30` | `0` → default. `PMP_MCP_TIMEOUT_SECS`. |
| `editor.command` | string | — | External editor executable or path. Resolution: `PMP_EDITOR`, then `[editor]`, then `$VISUAL`, then `$EDITOR`; no desktop-launcher fallback. |
| `editor.args` | string[] | `[]` | Arguments passed before the target directory; the directory is always the final argument (no shell). |
| `agent.idle_timeout_secs` | u64 | `120` | Auto-close of a session waiting for a reply; `0` disables it. `PMP_AGENT_IDLE_TIMEOUT_SECS`. |
| `logging.level` | string | `warn` | `trace/debug/info/warn/error`, case-insensitive, trimmed; invalid → keep previous. `PMP_LOG`. |
| `logging.file` | string | `pmp.log` | empty → no file logging; `PMP_LOG_FILE`. |
| `agents.<name>.command` | string | — | **required**; trimmed; empty → profile skipped. |
| `agents.<name>.args` | string[] | `[]` | passed to `command`. |
| `agents.<name>.env` | table<string> | `{}` | extra env for agent process; **secrets**. |

**Invalid input is safe.** A missing file is normal; malformed TOML (whole
file ignored), unknown keys, wrong types, zero/negative integers, out-of-range
retry counts, unknown palettes/tokens/colors, invalid log levels, an agent
profile without `command`, a blank profile name, or a non-table
`agents.<name>` all log a warning and fall back to the previous layer/default
— PMP always starts. `pmp config set` refuses to write invalid values or a
malformed file.

---

## Precedence

Lowest → highest:

1. **Built-in defaults.**
2. **Legacy `theme.toml`** (`palette`, `[colors]`; palette base + token
   overrides, merged below `config.toml`).
3. **`config.toml`.**
4. **Environment** (see table; wins over files; invalid env value → keep
   configured/default value).

Everything is resolved once in `Config::load()` at startup and injected
(composition root); the TUI, MCP server and repository never read the
environment themselves. `pmp config list`/`get` report which layer produced
each value: `default`, `config.toml`, `theme.toml`, `environment`.

---

## Environment variables

| Variable | Overrides | Effect |
|---|---|---|
| `NO_COLOR` | `appearance.colors` | non-empty → colors off. |
| `PMP_THEME` | palette | `default`/`bright`. |
| `PMP_ASCII` | `appearance.ascii` | non-empty → ASCII glyphs. |
| `PMP_REDUCED_MOTION` | `appearance.reduced_motion` | non-`0` → no animation. |
| `PMP_DB_BUSY_TIMEOUT_MS` | `database.busy_timeout_ms` | invalid → keep. |
| `PMP_DB_RETRY_ATTEMPTS` | `database.retry_attempts` | `1..=100`, invalid → keep. |
| `PMP_DB_RETRY_BASE_DELAY_MS` | `database.retry_base_delay_ms` | invalid → keep. |
| `PMP_DB_RETRY_MAX_DELAY_MS` | `database.retry_max_delay_ms` | invalid → keep. |
| `PMP_MCP_TIMEOUT_SECS` | `mcp.timeout_secs` | positive int, invalid → keep. |
| `PMP_EDITOR` | editor command | wins over `[editor]`; may include arguments (e.g. `code --wait`). Falls back to `$VISUAL`, then `$EDITOR`. |
| `VISUAL` | editor fallback | used after `[editor]` when `PMP_EDITOR` is unset. |
| `EDITOR` | editor fallback | used after `VISUAL`. |
| `PMP_AGENT_IDLE_TIMEOUT_SECS` | `agent.idle_timeout_secs` | int; `0` disables, invalid → keep. |
| `PMP_LOG` | `logging.level` | invalid → keep. |
| `PMP_LOG_FILE` | `logging.file` | name. |
| `XDG_CONFIG_HOME` | config dir | base for `$XDG_CONFIG_HOME/pmp/...`; honored on every platform, empty/unset falls back to the platform config dir. |
| `PMP_DATA_DIR` | data dir | complete data directory path (`<data>/pmp`); empty/unset falls back to the platform default. |
| `XDG_DATA_HOME` | data dir (Linux) | `$XDG_DATA_HOME/pmp`; ignored when `PMP_DATA_DIR` is set. macOS/Windows use their native app-data directories. |
| `HOME` | fallback base for XDG. | — |

Agent profiles are **not** settable via environment; use `config.toml`
(`pmp agents setup` / `pmp config` for `command`/`args`).

---

## `pmp config`

Inspect/edit `config.toml` without starting TUI/MCP or touching the DB.
Preserves comments and formatting (toml_edit); atomic replace; follows
symlinks; keeps file mode; refuses malformed TOML; validates with the same
rules as the parser; **never reads/prints/edits `agents.<name>.env`** (shown
`N variable(s) (hidden)`, editing rejected).

```bash
pmp config path                        # resolved path
pmp config list                        # every effective value + source layer
pmp config get logging.level           # one value
pmp config get appearance              # a section
pmp config set logging.level debug
pmp config set database.retry_attempts 9
pmp config set appearance.palette bright
pmp config set appearance.tokens.accent '#7aa2f7'
pmp config set agents.claude.command claude-agent-acp
pmp config set agents.claude.args '["--stdio"]'
pmp config set editor.command nvim
pmp config set editor.args '["--wait"]'
pmp config reset appearance.tokens     # remove a section
```

Settable keys mirror the table above. Environment still wins over the file.
Full reference: `pmp config --help`, `src/config_cli/help.txt`.

---

## ACP agent profiles

**ACP (Agent Client Protocol)** v1: PMP is the *client*; it launches a local
agent as a subprocess, talks JSON-RPC 2.0 over the child's stdio (one message
per line, `camelCase`, `snake_case` discriminators), and drives
`initialize → session/new → session/prompt`, answering
`session/request_permission`, reading `session/update`, `session/cancel`.
PMP speaks `protocolVersion: 1` and requires the agent to answer `1`
(`speaks ACP vN` otherwise); unknown fields/updates are ignored, not fatal.
PMP advertises **no** client capabilities (no `fs/*`, `terminal/*`,
elicitation); an agent that asks anyway is rejected. `clientInfo`
`{name:"pmp", title:"Project Manager Planner", version:<pmp version>}`.

A profile is `[agents.<name>]` in `config.toml`.

### Profile schema

```toml
[agents.claude]                       # <name>: letters/digits/-/_ only
command = "claude-agent-acp"          # REQUIRED: binary in PATH or absolute path
args = []                             # optional array of strings
env = { ANTHROPIC_API_KEY = "..." }   # optional table; extra env; SECRET
model = "sonnet-4.5"                  # optional default model (C21)
```

- **`name`**: non-blank; `[A-Za-z0-9_-]`; trimmed. Used to pick the agent
  (`pmp task run --agent <name>`, TUI picker, `pmp agents test <name>`).
- **`model`**: optional default model, validated against the model values
  the agent announces in `session/new`; an unavailable value refuses the run
  before the prompt. Without it, the TUI opens a model picker when the agent
  announces more than one model, and `pmp task run` keeps the agent default.
  Set it with `pmp config set agents.<name>.model <id>` (empty removes it).
- **`command`**: required, non-blank, trimmed; resolved against `PATH`
  (explicit paths with a separator must be executable); **a profile without a
  valid `command`, or with a blank name, is logged and skipped** — other
  profiles still work. Custom (non-catalog) agents work with a hand-written
  profile.
- **`args`**: passed verbatim.
- **`env`**: extra environment variables for the agent process, merged over
  PMP's environment. **Secrets belong here, not in `command`/`args`.**
- With several profiles configured, the TUI asks which to use; default is the
  only profile, else `claude`, else ask. `pmp task run --agent` is required.
  `acp::profiles::resolve` gives a clear `validation` error listing
  configured names; `agent_unavailable` if the binary can't start.

### Secrets

- `env` tables can hold API keys. They are **never printed or edited** by
  `pmp config`, `pmp agents`, `pmp doctor`, `pmp task`, or the TUI; values
  are **scrubbed (`***`)** from any agent output/error shown or recorded;
  `pmp agents setup` **never asks for tokens, never accepts secrets as
  arguments, never writes `env`**, preserves an existing `env` on
  overwrite, and keeps file permissions; `pmp agents test` output is
  sanitized. Keep `config.toml` at `0600`; PMP preserves its mode on edit.
  Don't commit it. No secret is ever written to logs, notes, `agent_runs`,
  or transcripts.

### `pmp agents setup`

Creates/updates one `[agents.<name>]` profile. **Never installs software**,
**never asks for tokens**, never touches `env`, preserves comments and other
keys; atomic write; idempotent. See `pmp agents setup --help`.

```bash
pmp agents setup                                     # interactive assistant
pmp agents setup --agent codex                       # skip the menu
pmp agents setup --agent antigravity --yes           # write w/o asking
pmp agents setup --agent codex --dry-run             # show TOML, write nothing
pmp agents setup --agent custom --name reviewer \
  --command /usr/local/bin/reviewer --args '["--acp"]' --yes
```

Flags: `--agent <id>` (`custom` for your own), `--name`, `--command` (custom
only), `--args '["…"]'` (custom only, TOML array), `--yes`, `--dry-run`.
Non-interactive (no TTY): requires `--agent`, and `--yes` to write (or
`--dry-run`); `--command`/`--args` only with `--agent custom`. Shows detected
state (installed+configured / installed, no profile / configured, executable
not found / not installed), prints official install instructions for a
missing agent, proposes catalog id or existing profile name (no duplicate).
Repeating an existing identical profile is a no-op; `--yes` overwrites only
`command`/`args`, preserving `env`. After an effective write it runs the
same handshake as `pmp agents test` (interactive asks first; `--dry-run`
never verifies); **a failed check keeps the saved profile**. Exit `0`
saved/nothing-to-do (even if optional check failed); `1` rejected
args/config/profile. Then press **i** / `pmp task run`.

### Supported agent catalog

Built-in, versioned with the binary (`src/acp/catalog.rs`, checked against
the ACP Registry); `pmp agents setup --agent <id>`. Nothing is downloaded.

| `--agent` | Agent | Command + args | Install | Auth |
|---|---|---|---|---|
| `claude` | Claude Agent | `claude-agent-acp` | `npm install -g @agentclientprotocol/claude-agent-acp` | agent login; `CLAUDE_CODE_EXECUTABLE` |
| `codex` | Codex | `codex-acp` | `npm install -g @agentclientprotocol/codex-acp` | ChatGPT login or API key (`CODEX_API_KEY`/`OPENAI_API_KEY`); `CODEX_PATH` |
| `antigravity` | Antigravity CLI | `agy acp` | <https://antigravity.google/docs/cli/overview> | Google sign-in; keyring |
| `copilot` | GitHub Copilot | `copilot --acp` | `npm install -g @github/copilot` | `/login` or `GH_TOKEN`/`GITHUB_TOKEN` |
| `cursor` | Cursor | `cursor-agent acp` | <https://cursor.com/docs/cli/acp> | `cursor-agent login` or `CURSOR_API_KEY` |
| `opencode` | OpenCode | `opencode acp` | <https://opencode.ai/docs> | `opencode auth login` |
| `pi` | Pi | `pi-acp` (`pi` in PATH) | `npm install -g pi-acp` | pi itself |

Profiles not matching any entry are "custom" and keep working.

### `pmp agents test`

`pmp agents test [PROFILE]` — without a profile, tests **every** configured
one. Launches the agent, sends ACP `initialize`, validates protocol `1`, a
**15 s** deadline, prints agent name/version, protocol version, available
auth methods, `N profile(s) tested: X ok, Y failed`; exit `1` if any fails;
always kills the child after a grace period; `env` values never printed;
nothing is written. `pmp doctor`'s agent check is a lighter "executable in
PATH" test; `pmp agents test` is the real handshake.

### What PMP sends an agent (ACP)

- **Working directory:** the project's `working_dir` (absolute, normalized;
  must exist). The task must not be `done`, every dependency must be `done`,
  else the run is refused. **`working_dir` is required to launch an agent**;
  other PMP features work without it. TUI shows why nothing launches.
- **`session/new`:** `cwd`, and injects a **`pmp` MCP server**: same `pmp`
  executable, same SQLite DB, **`pmp mcp --project <project_id>`**,
  `PMP_DATA_DIR` set to the parent's complete data dir so it opens the same DB
  on Linux, macOS and Windows. The agent can read context,
  add notes, update status/dependencies **only through official MCP tools**,
  never `pmp.db`. See [MCP contract](MCP-1.0.md).
- **`session/prompt`:** one user text message = the **same `implement-task`
  prompt** as the MCP `implement-task` prompt (`application::prompts`),
  naming `project_id`/`version_id`/`task_id`, task + `Context`/`Requirements`/
  `Benefits`, dependencies, recent notes, `pmp` MCP usage, and a workflow:
  work only this task; mark `in_progress`; read code/tests; keep change
  focused; run tests/lint; `add_task_note` progress+verification; never mark
  `done` yourself (PMP moves a successfully finished turn to `in_review` for
  the user to review and validate; failed or cancelled turns stay in
  progress); never bypass MCP/tests/review; PMP adds its own closing note and
  doesn't re-mark done. `pmp mcp` inside the agent is
  project-scoped.
- **Model selection (C21):** PMP keeps the `configOptions` announced in the
  `session/new` response, offers the option with `category: "model"` (or the
  conventional `model` id for older agents) and applies the choice with
  `session/set_config_option` (`{sessionId, configId, value}`, ACP v1). The
  picker shows `Agent default` plus every announced value, grouped values are
  flattened, and `Default` keeps the agent's current model. The effective model
  is stored in `agent_runs.model` and kept for follow-ups. A profile `model`
  or `pmp task run --model <id>` skips the picker; an unavailable value is a
  clear error before the prompt. No secrets are ever accepted in these fields.
- **`session/cancel`** on stop. Request timeout 30 s; prompt timeout 30 min;
  shutdown grace 5 s; orderly kill.
- **Permissions** (below). **`session/update`** streaming; **plans**,
  **tool calls**, text; PMP **records everything** (`agent_runs` + JSONL).

### Permissions

`session/request_permission` — **deny by default**; never leaves agent
waiting; only chooses an `optionId` the agent offered (never invents ids):

- **TUI:** modal dialog; `Deny`, **`Allow once`**, **`Allow always`** (per
  **project + agent + tool kind**, bounded `MAX_RULES = 64`, only ever widens
  what you named); **Ctrl+x** cancels. Unanswered → `cancelled`.
- **Headless `pmp task run`:** **denies** permission requests by default;
  `--allow-permissions` answers every request **`allow once`**; nothing is
  remembered; only use in a workspace where the agent may act unreviewed.
- Options kinds `allow_once|allow_always|reject_once|reject_always` from
  agent; unknown kinds → `other`; missing title → "The agent asks for
  permission".

### Form assistance

The **Assist** action of the project, version and task forms (**Ctrl+a**) launches the selected
`[agents.<name>]` profile in the project's `working_dir` (or the directory PMP
was started from for the first project). It applies the profile `model` and,
when the agent announces several models, the same model picker as a run. The
session receives **no** PMP MCP server: it only writes a proposal that the form
applies after Ctrl+y and saves with Ctrl+S. Esc closes it without touching the
draft.

### Agent runs

Every attempt (including launch failures, `session_id = "unstarted"`) is a
row in `agent_runs` (`id, task_id, agent_profile, session_id, status
running|finished|failed|cancelled, started_at, finished_at, stop_reason,
summary, transcript_path`), cascade-deleted with its task. A row covers one
**session**, not one turn: it is created before the first prompt, stays
`running` across follow-ups while the TUI keeps the session open, and closes
once (**Ctrl+d** anywhere, the **120 s idle timeout**, a failed connection or
leaving the TUI) with a single **closing note** on the task in the same
transaction;
each successful agent turn moves the task `in_progress -> in_review` and a
follow-up reopens it `in_review -> in_progress` until it finishes successfully
again; failed or cancelled turns leave it `in_progress` and closing a session
never introduces another status. The agent's injected MCP server rejects `done`
for its own task (`completion_requires_user`), so an external
`update_task_status(done)` gets `task_has_active_run` while PMP still runs it,
and the user marking the task done from the TUI closes the session first
(orderly close when idle; a confirmation that cancels the turn when it is still
running). In the agent panel, `y` accepts an idle live session on an
`in_review` task through the same path, closing the session before applying
`done` (incomplete dependencies still reject it with `dependency_blocked`);
retrying `finish` is safe, so the note is never duplicated. The note is deterministic and brief (at most 2 KiB):
it prefers the `pmp-summary` block the implementation prompt asks the agent to
end with, renders it as `Result`, `Changes` (up to five bullets), `Verification`
and `Next`, and references the run and its transcript. Without that block it
falls back to the last paragraph of the agent's text. No second LLM call is
made. `pmp task run` is single-turn and closes the session when its turn ends or
on Ctrl+C.

**Git requirement (C22).** Before every TUI or `pmp task run` launch, the
project's `working_dir` must be inside a Git repository that has at least one
commit and no uncommitted or untracked changes; otherwise the launch is refused
with the fix. Each run then gets a branch `pmp/task-<task id>-run-<run id>` and a
worktree `<data dir>/worktrees/run-<run id>` created from HEAD, and the agent
runs with that worktree as its working directory. The project's `working_dir`
is never changed. The worktree holds only what Git tracks: ignored files (for
example `.env` or `node_modules`) are not copied. The run row stores `repository_path`, `workspace_path`,
`workspace_branch`, `base_commit` and `cleanup_state` (`active` while running,
`retained` after it ends, `removed` once its worktree is deleted,
`branch_removed` once its branch is deleted too). Nothing is merged or deleted
automatically: a failed or cancelled run keeps its work for review. Only a launch
that failed before the agent did any work releases its empty worktree and branch.
The explicit cleanup removes the worktree (uncommitted changes need
`--discard-changes`), and the branch only when it has no commits outside the
checkout or with `--discard-commits`. The review flow is described in
[Git worktrees for agent runs](../README.md#git-worktrees-for-agent-runs).

The transcript at `<data dir>/runs/<run id>.jsonl` is versioned JSONL. Each
line is `{ v: 2, run_id, turn, ts, actor: pmp|user|agent|system, type:
session_open|session_resume|prompt|follow_up|session_update|turn_end|permission|session_close,
payload }`, with the profile's secret `env` values redacted and the file/directory created
with restrictive permissions. Older bare `session/update` transcripts are
still readable. The note keeps only the agent's text (never the prompts).
Permission decisions (`permission` entries, with tool kind, title and
`allowed once`/`allowed always`/`denied`/`cancelled`) live in the transcript,
not in task notes; the implementation prompt also asks the agent to use
`add_task_note` only for milestones, decisions and verification, never to repeat
the closing summary.

**Reopening a closed run (`r`).** A terminal (`finished`, `failed` or
`cancelled`) run with a real ACP session id, `cleanup_state = retained` and an
existing worktree directory can be reopened from the history overlay or a saved
run view as long as its task is not `done`, its saved profile is still
configured and no other session is active. PMP launches the profile with the
worktree as cwd, requires `agentCapabilities.loadSession`, subscribes before
calling `session/load` with the saved `sessionId`, exact `cwd` and the same
PMP MCP server (`project_id`, `run_id`, `task_id`, data dir), and captures the
replayed updates for the live conversation without rewriting them into the
historical JSONL. The JSONL gets a `session_resume` marker; later turns keep
the same `transcript_path`. The saved model is applied when the agent returns
`configOptions` and still offers it; otherwise the restored model is kept with
a warning. The session waits for a reply without sending a prompt, the panel
opens live with the follow-up box (`reopened` instead of turn 0) and the first
follow-up starts turn 1. The persisted row stays terminal/retained while idle
and only moves back to `running`/`active` when that first follow-up is sent;
closing without sending one changes neither the row nor notes. If the row
transition fails no prompt is sent and the session stays open with an error.
Any resume failure shuts the agent down and leaves the row, worktree and
transcript untouched; the agent must still have the session stored (or
`session/load` fails with a clear error).

Inspect with **a** (TUI full-screen agent chat: compact run context with run
number, agent, state and worktree branch, plus context tokens when the agent
reports `usage_update`; conversation attributed per participant —PMP, agent,
agent thinking, you and system—, thinking hidden by default with a compact
hidden-block count and `t` to show/hide it, newest saved transcript loaded
automatically when there is no live session, `h` opens the run history overlay
(`↑/↓`, **Enter** loads a transcript, `r` reopens the selected closed run, `c`
cleans up), `↑/↓`, `PgUp/PgDn`, `End`, `l` returns to the live session, `i` +
**Enter** for a follow-up, `Ctrl+x`, `Ctrl+d`, `Esc` closes the overlay or
returns and keeps the draft),
`list_agent_runs` (MCP), `pmp task` output, `pmp doctor`. See
[Sending a task to an agent](../README.md#sending-a-task-to-an-agent).

**Context token usage** comes only from ACP `usage_update`; PMP never
estimates it or reads agent-private files/extensions. Whether updates arrive
during a turn depends on the agent: with the current agents (pi-acp, opencode
acp) the report arrives when the turn ends, so the UI shows the last reported
value, keeps it across turns and follow-ups of the same session, and hides it
when another session/task or saved run is shown. An initial `usage_update` with
`used = 0` (sent when the session opens or the model changes) is not a
consumption report and keeps the indicator hidden until a `used > 0` value
arrives. Context sizes of 1,000,000 tokens or more are shown as `M` (`1M`,
`2M`).

---

## External editor (`E`)

Pressing uppercase `E` opens a directory in the configured external editor
without leaving the TUI. The terminal is suspended, the editor runs and is
waited for (so terminal editors such as `nvim`, `vim` or `nano` work), and the
TUI is restored and redrawn when it exits (GUI commands such as `code --wait`,
`zed` or `cursor` return quickly). The directory is passed as the final
argument directly to the process, never through a shell.

Where `E` applies:

- **Projects list**: the selected project's `working_dir`.
- **Version dashboard**: the newest run's worktree of the selected task when it
  is `active` or `retained`; otherwise the project's `working_dir`.
- **Agent view and history overlay (`h`)**: the visible live session's worktree
  or the run selected in the history. If that run has no active/retained
  worktree, PMP reports a clear error and does not silently open another
  directory.

Editor resolution is explicit, highest first:

1. `PMP_EDITOR` environment variable.
2. `[editor] command` + `args` in `config.toml`.
3. `VISUAL` environment variable.
4. `EDITOR` environment variable.

Environment values may include arguments, for example
`PMP_EDITOR="code --wait"`. There is **no** desktop fallback (`xdg-open`, `open`,
`cmd start`): when none is configured, `E` shows an error explaining how to set
`editor.command` or one of the variables. Missing commands, non-directory
targets and non-zero exits are reported as actionable errors.

```bash
pmp config set editor.command nvim
pmp config set editor.args '["-f"]'
PMP_EDITOR="code --wait" pmp
```

---

## `pmp doctor`

`pmp doctor` prints a **read-only** report and exits `1` if any check
**fails**, `0` otherwise, `2` if PMP dirs can't be resolved. It does **not**
migrate the DB or write logs (it creates+removes a probe file in writable
dirs; creates missing dirs; checks agent binaries in `PATH`).

```text
pmp doctor 1.0.0
environment      version / platform / executable
configuration    config.toml path, data dir, logs dir, database path,
                 exports dir, update cache path
database         pmp.db (+size), journal mode wal, schema version (migration
                 count), busy timeout + retry policy
permissions      data dir / logs dir / config dir writable
agents           each [agents.<name>]: binary in PATH (or 'pmp agents test N'
                 hint); 'none configured; run pmp agents setup'
logging          level (PMP_LOG), log file path
summary: N ok, N warn, N fail
```

- **ok** / **warn** (missing-but-creatable, e.g. DB/log not yet created,
  non-WAL journal, no schema history, no profiles, empty log disable) /
  **fail** (unwritable dir, broken DB, missing agent binary, …). Warn doesn't
  affect exit code; fail → exit 1 (usable as CI/script gate). Sample output in
  README. Use `pmp doctor` before filing a bug; then `pmp agents test`; then
  `pmp snapshot export`.

---

## Shared database and locking

TUI + `pmp mcp` + ACP-injected `pmp mcp` share **one SQLite file**. WAL mode;
`PRAGMA busy_timeout`; **bounded exponential-backoff retries**; compound
writes in `BEGIN IMMEDIATE`. `[database]` + `PMP_DB_*` tune it (see table).
Only a lock outlasting the whole budget surfaces as retryable
**`db_busy`**; transient locks are retried internally. Invalid values are
ignored. Schema **migrations run at startup** (not in `pmp doctor`); see
[Migration](MIGRATION-1.0.md). Never run two `pmp` processes against
different `pmp.db` copies; always one shared file.

---

## Legacy `theme.toml`

`~/.config/pmp/theme.toml` still honored; layered **below** `config.toml`:

```toml
palette = "bright"      # default | bright
[colors]
accent = "…"
muted = "dark gray"
status_done = "red"
```

Merged token-wise under `[appearance.tokens]`; `PMP_THEME` beats both.
Missing/malformed/unknown never stops PMP. Full `config.toml` setup doesn't
need it. `pmp config list` shows `theme.toml` as a source.

---

## Logs

JSON-lines to `~/.local/share/pmp/logs/pmp.log` (+ `.1` at 4 MiB);
**never stdout/stderr** (those carry MCP/TUI). `[logging] level|file`;
`PMP_LOG`, `PMP_LOG_FILE`. No secrets. `pmp doctor` reports path +
writability; not writing logs. Disable: `file = ""`. MCP-timeout failures
logged. See `help.txt` env list.
