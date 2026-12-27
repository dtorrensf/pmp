# PMP MCP 1.0 contract

PMP ships a built-in **MCP (Model Context Protocol) server** that exposes your
local projects, versions, tasks, notes, dependencies, compaction summaries and
agent-run history to any MCP client. This document is the **public, stable
contract of PMP 1.0.0**: every tool, resource, prompt and error code the server
speaks.

The contract is frozen by tests. `src/mcp/server/tests/contract.rs` pins every
tool name, its full input JSON Schema, its annotations, its `outputSchema`, the
exact resource and template list and the prompt definitions with insta
snapshots, and checks the documented error taxonomy against
`src/domain/error.rs`. A breaking change to anything in this document fails CI.

- [Transport and session](#transport-and-session)
- [Server capabilities and instructions](#server-capabilities-and-instructions)
- [Access policy: `--project` and `--read-only`](#access-policy---project-and---read-only)
- [Tool result envelope](#tool-result-envelope)
- [Domain model](#domain-model)
- [Tools catalog](#tools-catalog)
  - [Projects](#projects)
  - [Versions](#versions)
  - [Tasks](#tasks)
  - [Dependencies](#dependencies)
  - [Notes](#notes)
  - [Agent runs](#agent-runs)
  - [Compaction summaries](#compaction-summaries)
  - [Mutating tools](#mutating-tools)
- [Resources](#resources)
- [Prompts](#prompts)
- [Error codes](#error-codes)
- [Limits](#limits)
- [Change notifications](#change-notifications)
- [Worked example](#worked-example)

---

## Transport and session

- **Transport:** JSON-RPC 2.0 over **stdio**, one message per line. Nothing
  else is written to `stdout`; human diagnostics go to `stderr`, logs to
  `~/.local/share/pmp/logs/pmp.log`.
- **Start:** `pmp mcp [--project <id>] [--read-only]` (see `pmp mcp --help`).
  `--project <id>` accepts `--project 3` and `--project=3`; repeating an
  option is an error; unknown options exit `2`. A `--project` id that does not
  exist exits `2` before the server starts.
- **Database:** the server opens the shared SQLite store
  (`~/.local/share/pmp/pmp.db`; `$PMP_DATA_DIR/pmp.db` when set, or the
  platform data dir on macOS/Windows). The
  TUI, MCP clients and ACP agents launched by PMP read and write the **same
  file**; WAL mode, `busy_timeout`, bounded retries and `BEGIN IMMEDIATE`
  transactions keep concurrent writers safe. See
  [Shared database and locking](CONFIGURATION.md#shared-database-and-locking).
  Clients must never edit `pmp.db` directly; always go through tools.
- **Timeout:** every repository operation has a deadline
  (`[mcp] timeout_secs`, default `30`, `PMP_MCP_TIMEOUT_SECS` wins; a zero or
  invalid value keeps the default). A timed-out or failed operation returns
  the `internal` error and is logged server-side.
- **Session:**

```text
client -> initialize                 (protocolVersion, capabilities, clientInfo)
server <- initialize result          (protocolVersion, capabilities, serverInfo, instructions)
client -> notifications/initialized
client -> tools/list | tools/call | resources/list | resources/templates/list
        | resources/read | subscriptions/listen        (protocol 2026-07-28)
        | resources/subscribe | resources/unsubscribe  (legacy protocols)
        | prompts/list | prompts/get
server <- notifications/subscriptions/acknowledged
        | notifications/resources/list_changed | notifications/resources/updated
```

- `protocolVersion`: the server negotiates the version in `initialize`. It
  echoes any of `2024-11-05`, `2025-03-26`, `2025-06-18` or `2025-11-25`, and
  answers a newer request (including `2026-07-28`) with `2025-11-25`, the
  newest revision that still has the handshake. Protocol `2026-07-28` is
  reached with the inline lifecycle: a request carries its own `_meta`
  (`io.modelcontextprotocol/protocolVersion`,
  `io.modelcontextprotocol/clientCapabilities`, optional `clientInfo`) and the
  server answers with the 2026-07-28 result shape (`resultType: "complete"`,
  cache hints — `ttlMs`, `cacheScope`). Legacy peers get neither.
- `serverInfo`: `{ "name": "rmcp", "version": "3.13.0" }` in PMP 1.0.0 (the
  MCP SDK PMP is built with). PMP's own version is what `pmp --version` and
  `pmp doctor` print; **PMP's MCP *contract* version is `1.0`**, independent
  of the SDK version.
- `instructions`: a short workflow reminder (find tasks with `list_tasks`,
  check blockers with `get_task_dependencies`, `update_task_status` to
  `in_progress`/`in_review`/`done`, record progress with `add_task_note`, `claim_next_task`
  for atomic claiming; `Only change status for tasks you are actually working
  on. Use create_task only when the user asks for a new task.`). A scoped or
  read-only server appends a note describing the restriction.

## Server capabilities and instructions

`initialize` advertises:

```json
{
  "tools":     { "listChanged": false },
  "prompts":   { "listChanged": false },
  "resources": { "listChanged": true, "subscribe": true }
}
```

- `tools.listChanged` is `false`: the tool set is fixed for the process
  lifetime (it only shrinks under `--read-only` / `--project`, which are
  chosen at startup).
- `prompts.listChanged` is `false`.
- `resources.listChanged` is `true` and `resources.subscribe` is `true`.
- No `logging`, `completions`, `elicitation` or experimental capabilities are
  advertised.

## Access policy: `--project` and `--read-only`

Both are startup flags; nothing at runtime widens them.

**`pmp mcp --project <id>`** — narrows the server to one project:

- `list_projects` returns only that project; every resource is filtered to it.
- Any `project_id`, `version_id`, `task_id`, `note_id`, `summary_id`,
  `depends_on_id`/`depends_on_ids`, `move_task` target version, prompt id or
  resource id pointing outside the project is reported **exactly like a
  missing record** (`not_found`), so a scoped client cannot discover other
  projects. `get_project`, `list_versions`, … on foreign ids return
  `not_found`.
- `create_project` is **not offered** (`tools/list` omits it) and calling it
  directly is rejected with protocol error `invalid_params` and
  `data.code = "project_scope"`. A scoped server also cannot create versions
  or tasks in another project.
- Everything else (tasks, notes, dependencies, summaries, agent runs, prompts
  and resource reads inside the project) works unchanged.
- PMP itself launches ACP agents with a scoped server:
  `pmp mcp --project <project_id>` (see
  [Sending a task to an agent](../README.md#sending-a-task-to-an-agent)).

**`pmp mcp --read-only`** — hides every mutating tool:

- The [mutating tools](#mutating-tools) are removed from `tools/list`.
- Calling a hidden mutating tool anyway returns a tool-level error result
  (`isError: true`) with `code = "read_only"`:
  `{"code":"read_only","tool":"<name>"}` and a human message naming the tool.
- PMP injects `pmp mcp --project <id> --run-id <run> --task-id <task>` into
  every ACP run. The injected server rejects `done` for that task
  (`completion_requires_user`) but never restricts other tools or other tasks.
- An external `pmp mcp` server keeps the normal `done` rules. If the task has
  a `running` PMP ACP run it returns `task_has_active_run` instead, without
  changing status or closing the process.
- Read tools, resources, prompts and subscriptions are unaffected. No
  `notifications/resources/*` are emitted for rejected calls.
- Combines with `--project`. The server `instructions` note read-only mode.

## Tool result envelope

A successful `tools/call` returns `CallToolResult`:

```json
{
  "content": [ { "type": "text", "text": "<pretty JSON of the value>" } ],
  "structuredContent": { "...": "same JSON" },
  "isError": false
}
```

- `content[0]` is always a text block with the value as JSON;
  `structuredContent` carries the identical value (and must match
  `outputSchema`). On protocol `2026-07-28` the result also carries
  `"resultType": "complete"` and cache hints (`ttlMs`, `cacheScope`); legacy
  peers receive only the envelope shown above.
- Results that are a bare array on the text channel are wrapped as
  `{ "items": [...] }` in `structuredContent` (`list_projects`,
  `list_versions`, `list_agent_runs`); list tools that return pages use their
  named key (`tasks`, `notes`, `summaries`) plus pagination metadata.
- `outputSchema` (JSON Schema draft 2020-12, `type: "object"` at the root) is
  declared per tool; `annotations` are always present:
  `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint: false`.
- Full machine-readable schemas are always available at runtime via
  `tools/list`; this document names fields, `docs` never replaces schema.

**Tool errors** stay inside the tool result: `isError: true`, first a plain
text message, then a JSON block with `ErrorInfo`:

```json
{
  "code": "validation",
  "message": "task name cannot be empty",
  "retryable": false,
  "blockers": [ 4, 7 ]
}
```

`blockers` (task ids) is present only for `dependency_blocked` and
`confirmation_required`. `index` (0-based position in the request) is present
only when a `create_tasks_batch` element failed. `ErrorInfo` (`message`,
`retryable`, `blockers`, `index`) is produced for domain `AppError`s; **`read_only` uses its own small shape**
`{ "code": "read_only", "tool": "<name>" }` and is a tool-level error.
Protocol-level failures (`db_busy`, `internal`, `project_scope`, schema
violations, …) instead return a JSON-RPC `error` — see
[Error codes](#error-codes).

## Domain model

- **Project** `{ id, name, description, created_at, working_dir? }`.
  `id` is a positive integer; `created_at` is UTC `YYYY-MM-DD HH:MM:SS`;
  `working_dir` is an absolute, lexically normalized path or absent/`null`
  (projects not bound to a directory; only filesystem flows such as launching
  an ACP agent require it; `update_project` with `working_dir: ""` clears it,
  relative paths are rejected; `create_project` `working_dir` must be
  absolute).
- **Version** `{ id, project_id, name, description, status, created_at }`.
  `status` ∈ `backlog | open | released`. A project always has at least one
  version; every new project starts with default version `v0`. Listing order:
  `open`, then `backlog`, then `released`. Names are unique within a project.
  A task always belongs to exactly one version; dependencies never cross
  versions; `move_task` keeps dependencies within one version.
- **Task** `{ id, project_id, version_id, name, description, status, priority,
  created_at, completed_at }`. `status` ∈ `todo | in_progress | in_review | done`
  (snake_case on the wire). `priority` is an **integer `1 | 2 | 3`**
  (`1` Low, `2` Medium, `3` High) in output. `completed_at` is set when the
  task is `done`, cleared otherwise. `description` is plain Markdown; PMP
  manages three sections inside it, `## Context`, `## Requirements`,
  `## Benefits` (`get_task` returns them split as `sections`, and
  `create_task`/`update_task` accept them separately; text before the first
  heading counts as context; `update_task` merges only the sections you send).
  Names are non-blank, ≤ 200 bytes; text fields ≤ 100,000 bytes.
- **TaskSummary** (listings, `list_tasks`/`list_ready_tasks`): `id`,
  `project_id`, `version_id`, `name`, `status`, `priority`, `created_at`,
  `completed_at`, `depends_on_count`, `blocks_count`, plus `description`
  (string, only when `include_description: true`). `PageMeta` adds `total`,
  `limit`, `offset`, `has_more`.
- **TaskStats** (metrics, `get_project_stats`/`get_version_stats` and the
  `*/stats` resources): `tasks { todo, in_progress, in_review, done }`, `total`,
  `completion_percent`, `priority { low, medium, high }`, `ready`, `blocked`,
  `bottlenecks[]`, `recent_activity { days, completions[], last_completed_at }`.
  `ready` counts `todo` tasks whose dependencies are all `done`; `blocked`
  counts the remaining `todo` tasks (`ready + blocked = tasks.todo`).
  `bottlenecks` lists pending tasks with dependents, most dependents first,
  each `{ task_id, name, status, priority, dependents }`. `recent_activity`
  holds the last 14 UTC days oldest first (the last entry is today). Project
  metrics also carry `project_id` and `versions`; version metrics carry
  `project_id` and `version_id`. Both wrap the shared `TaskStats` under
  `stats`.
- **TaskNote** `{ id, task_id, content, created_at }`. Content non-blank,
  ≤ 100,000 bytes; notes are kept newest first. `get_task` embeds the 5 most
  recent notes; full history via `list_task_notes`.
- **TaskDependency** `{ task_id, depends_on_id }`. `task_id` depends on
  `depends_on_id`; both in the same version; no self-edges; no cycles
  (`dependency_cycle`); a task with incomplete (non-`done`) blockers cannot
  be marked `done` (`dependency_blocked` + `blockers`) nor claimed; at most
  500 dependencies per task. A task with any edges cannot change version
  (`invalid_transition`; clear with `set_task_dependencies` `[]` first).
- **VersionSummary** (compaction) `{ id, version_id, summary, snapshot_json,
  generated_at, created_at }`. At most one summary per version. `summary` is
  prose; `snapshot_json` is a `CompactSnapshot` (see below). Listings return a
  light **SummaryInfo** `{ id, version_id, summary_excerpt, summary_truncated,
  generated_at, created_at }` (first 280 characters, `…` when cut) and never
  the snapshot; use `read_version_summary` for the full record. Compaction
  freezes `done` tasks (with notes and dependencies), deletes them, keeps
  `todo` tasks; version becomes `released` when nothing remains unless
  `mark_released: false`; fails while any task is `in_progress` or `in_review`.
- **CompactSnapshot** `{ version, previous_summary, tasks, notes,
  dependencies }` — `preview_compact_version` returns exactly what
  `compact_version` would freeze; `previous_summary` enables recompacting
  while preserving prior knowledge.
- **AgentRun** `{ id, task_id, agent_profile, session_id, status,
  started_at, finished_at, stop_reason, summary, transcript_path, model,
  workspace }`. `model` is the effective model selected for the session
  (`null` when the agent announced no model selector).
  `workspace` is `null` for runs without a worktree, or `{ repository_path,
  path, branch, base_commit, state }` where `state` is `active | retained |
  removed | branch_removed` (C22: each run works in its own Git worktree).
  `status` ∈ `running | finished | failed | cancelled`. Every attempt to
  send a task to an ACP agent is recorded; `transcript_path` points to a
  JSONL file under `<data dir>/runs/`; deleted with its task. See
  [Sending a task to an agent](../README.md#sending-a-task-to-an-agent).

### Input enums

- Task `status` (`update_task_status`, `list_tasks` filter): `todo`,
  `in_progress`, `in_review`, `done`. A successfully finished ACP turn moves
  its task from `in_progress` to `in_review`; failed or cancelled turns leave
  it `in_progress`. In the TUI agent panel, `y` accepts an idle live session on
  an `in_review` task: it closes the session and marks the task `done` as an
  explicit user action (the same `dependency_blocked` validation applies). It
  does not change the injected MCP server, external writers or headless runs.
- Task `priority` **input** for `create_task`, `update_task_priority`,
  `list_tasks` filter: string `Low | Medium | High` (capitalized; output is
  integer `1|2|3`). `create_task` priority defaults to `Medium`.
- Version `status`: `backlog | open | released`.
- Unknown enum values, wrong types, missing required fields, blank names,
  oversized text, unknown ids → `validation` / protocol `invalid_params`.
- `updated_or_created_since` (`list_tasks`): UTC `YYYY-MM-DD` (midnight) or
  `YYYY-MM-DD HH:MM:SS`; matches tasks created, completed or noted at or
  after that time; invalid values → `validation`.

---

## Tools catalog

**39 tools**, `openWorldHint` always `false`. "read-only" = `readOnlyHint`;
"destructive" = `destructiveHint`; "idempotent" = `idempotentHint`.
Full input/output JSON Schemas: `tools/list`. `?` = optional.

### Statistics

Metrics shared by projects and versions (`get_project_stats`,
`get_version_stats`, and the resources `pmp://projects/{id}/stats` /
`pmp://versions/{id}/stats`). Both tools return the `TaskStats` described in
[the domain model](#domain-model) under `stats`:

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `get_project_stats` | `project_id` | `{ project_id, versions, stats: TaskStats }` over every version | read-only, idempotent |
| `get_version_stats` | `version_id` | `{ project_id, version_id, stats: TaskStats }` over one version | read-only, idempotent |

### Projects

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `list_projects` | — | array of `Project` | read-only, idempotent |
| `get_project` | `project_id` | `{ project, versions, tasks: { todo, in_progress, in_review, done } }` | read-only, idempotent |
| `create_project` | `name`, `description?`, `working_dir?` | `Project` (starts with default version `v0`) | additive (`readOnly=false, destructive=false, idempotent=false`); **not offered on `--project` servers** |
| `update_project` | `project_id`, `name`, `description?`, `working_dir?` | `Project`; omitted fields kept; `working_dir: ""` clears; relative rejected | destructive, idempotent |
| `delete_project` | `project_id`, `confirm?` (default `false`) | `{ kind:"project", id, removed:{ versions, tasks:{todo,in_progress,in_review,done}, summaries } }` | destructive, idempotent; **irreversible**; `confirmation_required` while any active (todo/in_progress/in_review) task, unless `confirm: true`; `blockers` lists active task ids |

### Versions

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `list_versions` | `project_id` | array of `Version`, `open`→`backlog`→`released` | read-only, idempotent |
| `get_version` | `version_id` | `{ version, tasks:{todo,in_progress,in_review,done}, summaries }` | read-only, idempotent |
| `create_version` | `project_id`, `name`, `description?`, `status?` (`backlog` default) | `Version`; name unique in project | additive |
| `update_version` | `version_id`, `name`, `description?`, `status?` | `Version`; omitted kept; `duplicate_name` if name taken | destructive, idempotent |
| `delete_version` | `version_id`, `confirm?` | `{ kind:"version", id, removed:{ versions, tasks, summaries } }`; tasks/notes/dependencies/summaries cascade | destructive, idempotent; `confirmation_required` while any active task, unless `confirm`; **prefer `compact_version` to keep history** |

### Tasks

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `list_tasks` | `project_id`, `version_id?`, `status?`, `priority?`, `query?`, `ids?` (≤500), `only_ready?`, `only_blocked?`, `updated_or_created_since?`, `limit?` (default 100, max 500, min 1), `offset?`, `include_description?` | `TaskPage { tasks: TaskSummary[], total, limit, offset, has_more }`; `only_ready`+`only_blocked` together → `validation`; blank `query` → `validation`; version must belong to project | read-only, idempotent |
| `list_ready_tasks` | `project_id`, `version_id?`, `limit?`, `offset?`, `include_description?` | `TaskPage`; ready = `todo` + every blocker `done`; highest priority first, then lowest id | read-only, idempotent |
| `claim_next_task` | `project_id`, `version_id?`, `note?` | `Task`, now `in_progress`; **atomic**: highest-priority ready task moved + optional `note` added in one step; `no_ready_task` if none, nothing changes | destructive, **not idempotent**; **mutating** |
| `get_task` | `task_id` | `{ task, sections:{context,requirements,benefits}, recent_notes[≤5], depends_on[], blocks[] }` | read-only, idempotent |
| `create_task` | `project_id`, `version_id`, `name`, `context`, `requirements`, `benefits`, `priority?` (`Low/Medium/High`, default `Medium`) | `Task`, `todo`; project + version checked; `version_id` must belong to `project_id` | additive; **use only when the user asks** |
| `create_tasks_batch` | `project_id`, `version_id`, `tasks[]` (each: `key`, `name`, `context`, `requirements`, `benefits`, `priority?`, `depends_on?`: strings = keys of tasks in this call, numbers = ids of existing tasks of the version), at most 500 | `{ tasks:[{ key, task }] }`, all `todo`; **atomic**: one transaction, validated as a whole (names, sections, keys, same-version dependencies, no cycles); any failure stores nothing and returns the code plus `index` of the offending task | additive; **not idempotent**; use to plan a whole version in one call |
| `update_task` | `task_id`, `name?`, `context?`, `requirements?`, `benefits?` | `Task`; omitted kept; section-merge; status/priority/dependencies **not** changed here | destructive, idempotent |
| `update_task_status` | `task_id`, `status` | `Task`; `todo→in_progress→in_review→done`, any transition allowed **except** `done` with incomplete dependencies → `dependency_blocked` + `blockers`; unknown id → `not_found`; an injected ACP run cannot mark its own task done → `completion_requires_user` (PMP moves it to `in_review` when the turn finishes successfully); an external server gets `task_has_active_run` while PMP runs that task; **mark `in_progress` when you start, `done` only after verification** | destructive, idempotent |
| `update_task_priority` | `task_id`, `priority` | `Task` | destructive, idempotent |
| `move_task` | `task_id`, `version_id` (target, same project) | `Task`; only version changes; no-op if already there; fails if any dependency/dependent exists → `invalid_transition`, clear first with `set_task_dependencies []`; cross-project target → `not_found`/`validation` | destructive, idempotent |
| `delete_task` | `task_id`, `confirm?` | `{ kind:"task", id, removed:{ versions:0, tasks:{…1}, summaries:0 } }`; notes and dependency links cascade | destructive, idempotent; **irreversible**; `confirmation_required` while `in_progress` or `in_review` or other tasks depend on it, unless `confirm`; `blockers` lists dependent ids; **prefer `done` to retire work** |

### Dependencies

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `get_task_dependencies` | `task_id` | `{ task_id, ready, blocked_by: TaskRef[], blocks: TaskRef[] }`; `TaskRef { id, name, status, priority }`; `ready` = todo + all blockers done; check before starting | read-only, idempotent |
| `get_task_dependents` | `task_id` | same `DependencyView`; what would be affected by changing/deleting the task | read-only, idempotent |
| `add_task_dependency` | `task_id`, `depends_on_id` | `{ task_id, depends_on_id }`; same version; rejects self-edges `validation`, cycles `dependency_cycle`, unknown ids `not_found`; adding an existing edge is a no-op | idempotent (additive) |
| `set_task_dependencies` | `task_id`, `depends_on_ids[]` (empty clears) | `{ task_id, depends_on_ids[] }` resulting ids; **atomic replace**; rejects self/cycles/cross-version; on error nothing changes | destructive, idempotent |
| `remove_task_dependency` | `task_id`, `depends_on_id` | `{ task_id, depends_on_id }`; removing a non-edge is a no-op; unknown ids `not_found` | destructive, idempotent |

### Notes

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `list_task_notes` | `task_id`, `limit?`, `offset?` | `NotePage { notes: TaskNote[], total, limit, offset, has_more }` newest first; unknown task `not_found` | read-only, idempotent |
| `add_task_note` | `task_id`, `content` | `TaskNote`; **record progress, decisions, verification as you work**; blank rejected; ≤100,000 bytes | additive |
| `delete_task_note` | `note_id` | `{ note_id }`; unknown `not_found` | destructive, idempotent |

### Agent runs

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `list_agent_runs` | `task_id` | array of `AgentRun` newest first; `running/finished/failed/cancelled`, `stop_reason`, `summary`, `transcript_path`; unknown task `not_found` | read-only, idempotent |

### Compaction summaries

| Tool | Params | Returns | Annotations |
|---|---|---|---|
| `preview_compact_version` | `version_id` | `CompactSnapshot`, no changes; **review before `compact_version`** | read-only, idempotent |
| `compact_version` | `version_id`, `summary`, `mark_released?` (default `true`) | `VersionSummary`; freezes `done` tasks, deletes them, atomic; fails `validation` if any `in_progress` or `in_review`, or nothing to freeze; recompacting must preserve `previous_summary`; `mark_released` ignored while `todo` remain; summary text ≤100,000 bytes | destructive, **not idempotent** |
| `list_version_summaries` | `version_id`, `limit?`, `offset?` | `SummaryPage { summaries, total, limit, offset, has_more }` newest first; each item is a light `SummaryInfo` (id, dates, 280-char excerpt) with **no `snapshot_json`**; read the full record with `read_version_summary`; at most one | read-only, idempotent |
| `read_version_summary` | `version_id`, `summary_id` | `VersionSummary`; version mismatch → `not_found` | read-only, idempotent |
| `delete_version_summary` | `version_id`, `summary_id` | `{ summary_id }`; frozen tasks are **not** restored; version mismatch → `not_found` | destructive, idempotent |
| `export_version_summary` | `summary_id` | `{ path }`; self-contained Markdown + Mermaid written inside PMP's exports folder; no destination parameter; does not change records | `readOnly=false, destructive=false, idempotent=false`, **no data change**; still listed as mutating for `--read-only` (hidden/rejected); no `resources/*` notification |
| `export_release_notes` | `version_id`, `summary_id?` | `{ path }`; release notes Markdown (executive summary, version metrics, completed changes, remaining work, Changelog entry) written inside PMP's exports folder; merges the frozen summary chain (default: latest summary) with live tasks; no destination parameter; does not change records | `readOnly=false, destructive=false, idempotent=false`, **no data change**; still listed as mutating for `--read-only` (hidden/rejected); no `resources/*` notification |

> Note on the export tools (`export_version_summary`, `export_release_notes`):
> they write a file (hence `readOnlyHint=false`) but change no PMP record. They
> are listed as **mutating** for `--read-only` purposes (hidden/rejected under
> `--read-only`; the server never emits `resources/*` notifications for them
> because they change no record).

### Mutating tools

These **23** tools are hidden under `--read-only` and rejected if called:
`create_project`, `update_project`, `delete_project`, `create_version`,
`update_version`, `delete_version`, `create_task`, `create_tasks_batch`, `update_task`,
`update_task_status`, `update_task_priority`, `move_task`, `delete_task`,
`claim_next_task`, `add_task_dependency`, `remove_task_dependency`,
`set_task_dependencies`, `add_task_note`, `delete_task_note`,
`compact_version`, `delete_version_summary`, `export_version_summary`,
`export_release_notes`. (And
`create_project` is additionally hidden under `--project`.) The list matches
every tool with `readOnlyHint: false` (checked by test).

---

## Resources

JSON resources (`mimeType: application/json`, UTF-8 text; **read-only**;
empty result sets are `[]`, not errors; ids that don't exist or are out of
scope → protocol `not_found`; malformed ids / unknown URI shapes → protocol
`invalid_params` "unsupported resource uri"/"invalid … id"). Responses are
capped at 1 MiB.

**Concrete resource** (`resources/list`, paginated `cursor`, 50/page):

| URI | Content |
|---|---|
| `pmp://projects` | array of `Project` (filtered to the scoped project) |

**Resource templates** (`resources/templates/list`, paginated `cursor`, 50/page):

| `uriTemplate` | Content |
|---|---|
| `pmp://projects/{id}` | `Project` |
| `pmp://projects/{id}/tasks` | all `Task`s of the project (every version), ordered |
| `pmp://projects/{id}/versions` | `Version[]`, `open`→`backlog`→`released` |
| `pmp://projects/{id}/stats` | `ProjectStats`, same value as `get_project_stats` |
| `pmp://versions/{id}/tasks` | `Task[]` of one version |
| `pmp://versions/{id}/summaries` | `VersionSummary[]` of one version |
| `pmp://versions/{id}/stats` | `VersionStats`, same value as `get_version_stats` |
| `pmp://summaries/{id}` | one `VersionSummary` incl. `snapshot_json` |

Read with `resources/read { uri }`. `pmp://projects/{id}/tasks` and
`pmp://versions/{id}/tasks` return full `Task`s, not summaries.

**Subscriptions.** Two mechanisms, chosen by the negotiated protocol:

- **Legacy (`resources/subscribe { uri }` / `resources/unsubscribe`):**
  subscribable URIs are `pmp://projects`, `pmp://projects/{id}`,
  `pmp://projects/{id}/tasks`, `pmp://projects/{id}/versions`,
  `pmp://projects/{id}/stats`, `pmp://versions/{id}/tasks`,
  `pmp://versions/{id}/summaries`, `pmp://versions/{id}/stats`,
  `pmp://summaries/{id}`; out-of-scope or unknown URIs are rejected
  (`not_found`/`invalid_params`). Subscriptions live for the session.
- **Protocol `2026-07-28` (`subscriptions/listen`):** one long-lived request
  whose `notifications` filter opts in to `resourcesListChanged` and/or lists
  `resourceSubscriptions` URIs (the same `pmp://…` set as legacy; URIs that
  never change are simply never notified). The server
  acknowledges with `notifications/subscriptions/acknowledged` (the accepted
  filter plus `io.modelcontextprotocol/subscriptionId`), streams the accepted
  notifications with that id in `_meta`, and closes the stream with a
  `subscriptions/listen` result when the request is cancelled.

---

## Prompts

4 prompts (`prompts/list`, `prompts/get`; `listChanged=false`; args are
**strings**, `required`; `task_id`/`version_id` must be positive integers;
unknown or out-of-scope ids → `invalid_params`/`not_found`; prompts render
**one `user` text message**; prompts never change data):

| Prompt | Arg | What it renders |
|---|---|---|
| `implement-task` | `task_id` | **The same template PMP sends to ACP agents.** Full task (`Context`/`Requirements`/`Benefits`, `(not provided)` for empty), status, priority, `project_id`/`version_id`/`task_id`, `## Dependencies` (blocked_by `#id name — status (priority)` or "None"), up to 5 recent notes, a `## PMP MCP server` section (project-scoped `pmp mcp --project`, `add_task_note` only for milestones/decisions/verification, `update_task_status`, `list_agent_runs`, never edit `pmp.db`, PMP adds the closing note), a `## Closing note` section (the `pmp-summary` block: `result`, `changes` up to five bullets, `verification`, `next`; 1–2 KiB, no duplicate note) and an 8-step `## Workflow`. |
| `plan-version` | `version_id` | read-only planning: `get_version`, `list_tasks include_description=true`, `get_task_dependencies`, output goal/scope/sequencing/parallel/blockers/acceptance, flag missing requirements/oversized tasks/unclear deps, ordered plan with task ids; stop unless asked to apply; no mutations |
| `review-version` | `version_id` | read-only release-readiness review: incomplete/blocked work, cycles, missing verification, Requirements/Benefits check, findings by severity with task ids + evidence, verified vs unverified checks, recommendation ready / ready-with-caveats / not-ready; no changes |
| `release-notes` | `version_id` | draft Markdown release notes from completed tasks + compacted summaries only; `get_version`, `list_version_summaries`+`read_version_summary`, `list_tasks`; summary, highlights, fixes, breaking changes, upgrade notes; user-visible impacts, link task ids; no invented changes; no mutation |

`implement-task` on a `--project` server only sees that project's tasks.

---

## Error codes

PMP uses **one stable taxonomy** across the TUI, MCP and ACP (`ErrorCode` in
`src/domain/error.rs`, serialized snake_case). **Codes never change meaning;
new failures get new codes.** Clients react to `code`, never to message text.

### Error shape

**Tool-level errors** (`isError: true`, NOT JSON-RPC errors): human text +
`ErrorInfo` JSON:

```json
{ "code": "...", "message": "...", "retryable": true|false, "blockers": [ … ] }
```

**Protocol-level errors** (JSON-RPC `error`): `{ code, message, data }` where
`data.code` is the stable code (and `data.retryable`, `data.blockers` when
present; `data` may carry just `code`). JSON-RPC `code` is `-32602
invalid_params`, `-32002 resource_not_found`, or `-32603 internal_error`; the
PMP code is in `data`. (`data.code` values `not_found`, `db_busy`, `internal`,
`project_scope`, `read_only`…; `read_only` here is always tool-level.)

### Codes

| `code` | `retryable` | `blockers` | Where | Meaning |
|---|---|---|---|---|
| `not_found` | no | no | tool + protocol | Record doesn't exist, wrong parent, version/task mismatch, **or not visible to a `--project` server** (scoped servers report out-of-scope exactly like missing); resource `not_found`. |
| `validation` | no | no | tool + protocol | Input rejected: blank name, oversized text, wrong relationship (e.g. version not in project, cross-version dependency, `only_ready`+`only_blocked`, invalid `updated_or_created_since`, `working_dir` not absolute, blank `query`, invalid cursor, response too large, unknown prompt arg, migration error). |
| `duplicate_name` | no | no | tool | A record already uses that name in scope (project, version, …). |
| `dependency_blocked` | no | **yes** | tool | `done` on a task with incomplete dependencies, or claiming; `blockers` lists blocking task ids; finish blockers first. |
| `dependency_cycle` | no | no | tool | Dependency edge would close a cycle; nothing changed. |
| `confirmation_required` | no | **yes** | tool | Destructive change would remove active work/dependents; `blockers` lists affected ids; **retry with `confirm: true`** (`delete_project`/`delete_version`/`delete_task`). |
| `invalid_transition` | no | no | tool | State change not allowed (e.g. `move_task` with dependency edges; re-clear them first). |
| `no_ready_task` | no | no | tool | `claim_next_task`: no `todo` task with all dependencies `done` matches; nothing changed. |
| `completion_requires_user` | no | no | tool | The MCP server injected into a PMP ACP run tried to mark its own task `done`; the task stays `in_progress` (PMP moves it to `in_review` when the turn finishes successfully), the session stays open, and the user validates the work. Other tools and statuses keep working. |
| `task_has_active_run` | no | no | tool | An external MCP writer tried to mark `done` a task with a PMP-managed ACP run still `running`; nothing changed and the run was not closed. Finish or close it from the TUI first. |
| `db_busy` | **yes** | no | protocol | Store is locked past the retry budget; **retry later**. See [locking](CONFIGURATION.md#shared-database-and-locking). |
| `agent_unavailable` | **yes** | no | tool + CLI | Configured agent binary couldn't be started (`pmp task run`, TUI; ACP). Retry later/install agent. (Not produced by pure MCP tools.) |
| `agent_failed` | no | no | tool + CLI | Agent started but session/turn failed. |
| `internal` | no | no | protocol | Unexpected failure; **details are logged server-side, never sent**; message is always `internal error`. |
| `read_only` | no | no | tool | Server runs `--read-only`; mutating tool rejected; `data`/`info` includes `tool`. Nothing changed. |
| `project_scope` | no | no | protocol | `create_project` on a `--project` server; rejected `invalid_params`. |

Notes:

- **Retryable** = `retryable: true`: only `db_busy` and `agent_unavailable`.
  Everything else retrying won't help (fix input / state / auth first).
- **`internal` sanitization**: SQLite/SQL/path details never reach the client;
  `AppError::DbError`/`Internal` → `internal`.
- **`not_found` uniformity** on scoped servers: foreign ids == missing ids.
- **`validation` vs `invalid_params`**: for *tools*, domain validation failures
  come back as `isError` `validation`; malformed tool *arguments* (schema
  mismatch, bad JSON, wrong type) are protocol `invalid_params`; for
  *resources/prompts*, domain validation is protocol `invalid_params`.
- `no_ready_task`, `confirmation_required`, `agent_*` are 1.0.0 additions to
  the shared taxonomy; `read_only`/`project_scope` are MCP-layer codes.
- The TUI renders the same code as the error toast. `pmp task run --json`
  emits `error` events with `code` = the same `code` string. See
  [`pmp task run`](../README.md#sending-a-task-to-an-agent).

### `pmp task run` exit codes (CLI counterpart)

`0` agent ended its turn (incl. refusal); `1` session failed/cancelled;
`2` bad usage, unknown profile, or task cannot start. `--json` uses
`start|update|plan|tool|permission|finish|error` events; `cancelling` on
Ctrl+C. Same error `code` strings.

---

## Limits

| Limit | Value |
|---|---|
| Max response size | **1,000,000 bytes** (`MAX_RESPONSE_BYTES`); narrow query or paginate; structured duplicates ≈2× wire size |
| Page size | `limit` default **100**, clamped `1..=500`; `offset`; `total`,`has_more`. `claim`/ready default ordering priority then id |
| Resource page | `cursor` offset pagination, **50**/page |
| `ids` filter | ≤ **500** ids |
| Dependencies | ≤ **500** per task; no self/cycles; same version |
| Names | non-blank, ≤ **200 bytes** |
| Free text | description/notes/summary/query ≤ **100,000 bytes** |
| Recent notes in `get_task` | **5** |
| MCP repo operation timeout | `[mcp] timeout_secs` default **30 s**; `PMP_MCP_TIMEOUT_SECS`; invalid/0 ignored |
| `agent_runs` retention | none; grows; transcripts are JSONL files, not in DB |

---

## Change notifications

After **every successful mutating call** (`access::changes_data`), and only
then, the server sends:

1. `notifications/resources/list_changed` (when the client opted in), and
2. `notifications/resources/updated` for each affected URI the client
   **subscribed** to.

An open `subscriptions/listen` stream (protocol `2026-07-28`) receives both,
filtered by its accepted filter and tagged with its subscription id. Without
such a stream, legacy `resources/subscribe` clients receive the same
notifications at peer level.

Affected URIs: `pmp://projects`, `pmp://projects/{id}`,
`pmp://projects/{id}/tasks`, `pmp://projects/{id}/versions`,
`pmp://projects/{id}/stats`, `pmp://versions/{id}/tasks`,
`pmp://versions/{id}/summaries`, `pmp://versions/{id}/stats`, and
`pmp://summaries/{id}` when relevant (both sides of `move_task`, source
version of notes, …). `export_version_summary` and `export_release_notes`
write a file but change no record → **no notification**. Failed/`isError` calls → **no notification**.
Rejected `read_only` → no notification. Keep subscribed clients in sync by
refetching on `list_changed`. `pmp://…` state changed by **other** writers
(TUI, ACP agents, another MCP client) on the shared DB is **not** pushed;
only changes through this server emit notifications. The TUI independently
re-reads the store.

---

## Worked example

```jsonc
// -> initialize
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
  "protocolVersion":"2024-11-05","capabilities":{},
  "clientInfo":{"name":"example","version":"1.0.0"}}}
// <- result { protocolVersion:"2024-11-05", capabilities:{...}, serverInfo, instructions }
// -> notifications/initialized
{"jsonrpc":"2.0","method":"notifications/initialized"}

// find work
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
  "name":"list_ready_tasks","arguments":{"project_id":3,"limit":5}}}
// or atomically take it:
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
  "name":"claim_next_task","arguments":{"project_id":3,"note":"starting"}}}

// inspect blockers
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
  "name":"get_task_dependencies","arguments":{"task_id":213}}}

// record progress, close
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
  "name":"add_task_note","arguments":{"task_id":213,"content":"docs done; tests green"}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
  "name":"update_task_status","arguments":{"task_id":213,"status":"done"}}}
// <- notifications/resources/list_changed (+ updated for subscribed URIs)

// or fetch the ready-made prompt
{"jsonrpc":"2.0","id":7,"method":"prompts/get","params":{
  "name":"implement-task","arguments":{"task_id":"213"}}}
// or read a resource
{"jsonrpc":"2.0","id":8,"method":"resources/read","params":{
  "uri":"pmp://projects/3/tasks"}}
```

---

See also: [CONFIGURATION.md](CONFIGURATION.md) ·
[MIGRATION-1.0.md](MIGRATION-1.0.md) ·
[`help.txt`](../help.txt) · [`README.md`](../README.md).
