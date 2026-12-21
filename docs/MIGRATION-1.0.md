# Migration guide: PMP 0.6.x → PMP 1.0.0

PMP 1.0.0 keeps your data. Upgrading from **any 0.6.x** (0.6.0, 0.6.1, …)
runs **schema migrations automatically on first start**, takes a **backup
first**, and is designed to be safe and reversible. This guide is the safe
upgrade path, what changes, and how to roll back.

> TL;DR
> ```bash
> # 1. stop PMP
> cp -a ~/.local/share/pmp/pmp.db ~/pmp.db.bak-0.6.x          # manual copy (always safe)
> pmp snapshot export --output ~/pmp-snapshot-0.6.x.json      # portable, IF your 0.6.x has `pmp snapshot`
> # 2. install PMP 1.0.0 (cargo install … / release binary), keep old binary handy
> pmp doctor                                                  # 3. verify
> pmp agents test                                             # optional, if you use ACP
> ```
> Automatic backup + restore covers a failed migration; the manual copy +
> snapshot cover everything else. Roll back by restoring the copy (or old
> binary + old `pmp.db`).

---

## 1. What 1.0.0 changes (and what doesn't)

**Unchanged / compatible:**

- Same **single local SQLite file** `~/.local/share/pmp/pmp.db`
  (`$XDG_DATA_HOME/pmp`); same WAL + `busy_timeout` + retry model; same
  `pmp.db`-never-edit rule.
- **Data is preserved.** Migration tests replay a real 0.6.x database and
  assert every project, version, task, note, dependency, summary, status,
  priority and timestamp survives; ids are stable; nothing is dropped.
- `pmp` TUI, `pmp mcp`, `pmp --version`, `pmp --help`, `pmp -v`, `pmp -h`,
  `pmp mcp --project/--read-only`, `pmp mcp --help`, `--project 3` /
  `--project=3` still work.
- **MCP contract 1.0**: previously-existing MCP **tool names and semantics
  are kept**; **error `code`s never change meaning; new failures get new
  codes.** 1.0.0 *adds* capabilities (below). **Re-read `tools/list`,
  `resources/*`, `prompts/list`** rather than hardcoding.
- Snapshot format `pmp.snapshot` `schema_version: 1` readable.

**New in 1.0.0 (additive):**

- **Frozen, public MCP 1.0 contract** — 39 tools, 1 resource + 8 templates,
  4 prompts, full JSON Schemas, annotations, `structuredContent` +
  `outputSchema`, stable error taxonomy, `resources.listChanged` /
  `resources.subscribe`, `--project` scoping + `--read-only`. See
  [MCP-1.0.md](MCP-1.0.md).
- **ACP agent orchestration** — PMP as ACP client; `[agents.<name>]`
  profiles; **i**/**a**/**Ctrl+x** in the TUI; headless **`pmp task run`**;
  `pmp agents setup` / `pmp agents test`; project-scoped `pmp mcp` injected
  into agent sessions; permissions + allowlist; `agent_runs` history +
  JSONL transcripts. See [CONFIGURATION.md](CONFIGURATION.md).
- **`config.toml`** unified config + **`pmp config`**; **`pmp doctor`**;
  **`pmp snapshot`**; **automatic pre-migration backup**; **`working_dir`**
  on projects; `agent_runs` table; `project_working_dir` column (V7).
- New shared error codes: `confirmation_required`, `no_ready_task`,
  `read_only`, `project_scope`, `agent_unavailable`, `agent_failed`, …
  (`not_found`/`validation`/`duplicate_name`/`dependency_blocked`/
  `dependency_cycle`/`invalid_transition`/`db_busy`/`internal` unchanged).
- `list_tasks` paginated `TaskSummary` + filters; `list_ready_tasks`;
  `claim_next_task`; `get_*`; safe `delete_*`; `move_task`;
  `set_task_dependencies`; `list_agent_runs`; compaction summary tools;
  MCP prompts; `listChanged` notifications. (A 0.6.x client keeps working
  with what it used.)

**No schema downgrade.** 1.0.0 can read 0.6.x DBs; a 1.0.0-migrated DB
(schema 8) **cannot be opened by 0.6.x**. Roll back by restoring a pre-1.0
copy (below), not by pointing 0.6.x at the migrated file.

---

## 2. Safe upgrade procedure

1. **Close everything.** Stop the TUI, `pmp mcp`, any ACP agents, other
   tools. No process should hold `pmp.db`.
2. **Back up manually** (defense in depth; the automatic backup is
   additional, not a replacement):

   ```bash
   cp -a ~/.local/share/pmp ~/pmp-data-backup-0.6.x
   cp -a ~/.local/share/pmp/pmp.db ~/pmp.db.bak-0.6.x
   cp -a ~/.config/pmp ~/pmp-config-backup-0.6.x    # if you have config
   ```

   Also note where `pmp.db` lives (`pmp doctor` on the old version, or
   `pmp config path`, `$XDG_DATA_HOME`). WAL sidecars `pmp.db-wal` /
   `pmp.db-shm` don't need separate copying if no process is running; copying
   the whole directory is safest. Checkpointing isn't required.
3. **Export a portable snapshot** (extra safety; human-readable JSON; not a
   DB backup). Step 2's manual copy always works; additionally export a
   portable snapshot. Run `pmp snapshot export` **with your old binary if it
   supports `pmp snapshot`, or with PMP 1.0.0 after upgrading**; a snapshot
   written from a schema-6/7 DB is re-importable by 1.0.0:

   ```bash
   pmp snapshot export --output ~/pmp-snapshot-0.6.x.json
   ```

4. **Install PMP 1.0.0** (keep the 0.6.x binary for rollback). `Cargo.toml`
   version `1.0.0`. No `config.toml` migration is needed — it's optional and
   backward-compatible; see [CONFIGURATION.md](CONFIGURATION.md).
5. **First start.** `pmp` (or `pmp doctor` — note `pmp doctor` itself does
   **not** migrate; opening `pmp`/`pmp mcp`/`pmp task`/`pmp snapshot` does).
   PMP:
   - checks `refinery_schema_history`, computes **pending migrations**;
   - writes **automatic backup** `backups/…` (below) **first**;
   - applies pending migrations **in order**, each atomically;
   - on **failure**: **restores** the backup, removes `-wal`/`-shm`, reports
     `migration failed (…); the database was restored from the backup at
     <path>`, names the backup path, does **not** leave a half-migrated DB;
     if restore itself fails, says so and names the backup.
   - if a **backup can't be written, the upgrade aborts** (no migration
     runs).
6. **Verify**:

   ```bash
   pmp doctor                    # exits 0; schema version: 8; journal wal
   pmp config list               # config resolved as expected
   pmp agents test               # if you use ACP (configure profiles first)
   ```

   `pmp doctor` `database → schema version` should be **8**; `journal mode
   wal`; `ok`/`warn`/`fail`; exit code. Your projects/tasks should be intact.
7. **ACP setup (new in 1.0.0, optional).** Add at least one agent profile
   and a project `working_dir`:

   ```bash
   pmp agents setup              # or `pmp agents setup --agent codex --yes`
   ```

   ```toml
   # ~/.config/pmp/config.toml
   [agents.claude]
   command = "claude-agent-acp"   # + install; see CONFIGURATION.md catalog
   ```

   Rebind any project's `working_dir` (absolute path) if you'll send tasks
   to agents (`update_project` / project form; created projects default to
   the launch directory). Then **i** in the TUI or `pmp task run …`. Nothing
   ACP is required for MCP/TUI use. Review
   [Permissions](CONFIGURATION.md#permissions).
8. **MCP clients.** Re-point clients at `pmp mcp`; read `instructions`;
   re-discover `tools/list`/`resources`/`prompts`. Consider
   `pmp mcp --project <id>` and/or `pmp mcp --read-only`. Ensure clients
   handle `isError`, `structuredContent`, `notifications/resources/*`, and
   the error taxonomy ([MCP-1.0.md](MCP-1.0.md)).

---

## 3. Automatic backup before migrations (details)

`src/db/backup.rs`. Before applying **pending** migrations to an **existing**
database:

- **Location:** `backups/` **next to `pmp.db`**
  (`~/.local/share/pmp/backups/`, `$XDG_DATA_HOME/pmp/backups/`). A copied
  data dir keeps backups together.
- **Name:** `pmp-pre-migration-schema-<from>-to-<to>-<timestamp>.db`
  (`pmp-pre-migration-schema-6-to-8-…db`, `…-7-to-8-…`; unique suffix;
  sanitized). Label `pre-migration-schema-{from}-to-{to}`.
- **Consistent copy:** SQLite **`VACUUM INTO`** (includes WAL; no half
  pages); written to temp, **fsync**, **atomic rename**; either no backup or
  a complete one.
- **When created:** only if schema `from != 0`, **pending** migrations
  exist, and DB isn't in-memory. **Brand-new DB** → no backup. **Already
  current** → no backup. **Reopening an up-to-date DB** → no extra copies.
- **Failure to back up** → migration **not** run; error.
- **On migration error:** **`restore_backup`**: copy backup → temp, fsync,
  remove `pmp.db-wal`/`pmp.db-shm`, atomic rename over `pmp.db`; every
  connection must be closed; error message names backup path; automatic
  restore failure → message says DB left untouched + backup path. You can
  also restore **by hand**:

  ```bash
  # stop all pmp processes
  cp backups/pmp-pre-migration-schema-6-to-8-<ts>.db ~/.local/share/pmp/pmp.db
  rm -f ~/.local/share/pmp/pmp.db-wal ~/.local/share/pmp/pmp.db-shm
  ```

- **Backups are not auto-deleted.** Clean up `backups/` manually once
  verified. A pre-1.0 backup you keep lets you roll back fully.

---

## 4. Schema migrations (what runs)

`src/db/schema.rs`, `src/db/migrations/`, **refinery**, embedded in the
binary; table `refinery_schema_history`; ordered; applied at startup;
`schema::latest_version()` = **8** in 1.0.0.

| Migration | Adds | Introduced |
|---|---|---|
| `V1__init` | projects, tasks, dependencies | 0.1 |
| `V2__task_notes` | `task_notes` | … |
| `V3__versions` | `versions`, task→version | 0.5 |
| `V4__version_summaries` | `version_summaries` | 0.5 |
| `V5__task_completed_at` | `tasks.completed_at` | … |
| `V6__version_backlog_status` | version `backlog` status | **0.6.0 (schema 6)** |
| `V7__project_working_dir` | `projects.working_dir` (nullable; existing → `NULL`) | **0.6.1 (schema 7)** |
| `V8__agent_runs` | `agent_runs` table + index | **1.0.0 (schema 8)** |
| `V9__agent_run_workspaces` | per-run worktree metadata | 1.0.0 |
| `V10__agent_run_model` | `agent_runs.model` | 1.0.0 |
| `V11__task_in_review_status` | task `in_review` status | current |

- **From PMP 0.6.0:** schema **6 → 8** (V7 + V8); backup
  `pmp-pre-migration-schema-6-to-8-…`.
- **From PMP 0.6.1:** schema **7 → 8** (V8); backup
  `pmp-pre-migration-schema-7-to-8-…`.
- **`V7__project_working_dir`**: `ALTER TABLE projects ADD COLUMN
  working_dir TEXT`; existing projects `NULL` (no dir); nothing rewritten;
  new projects default to launch dir; ACP requires it for launching.
- **`V8__agent_runs`**: new table; **no change to existing tables**; runs
  cascade-delete with task; starts empty.
- Everything else (`tasks`, `versions`, `task_notes`, `task_dependencies`,
  `version_summaries`, `projects`, ids, timestamps, `refinery_schema_history`)
  untouched.

Check anytime without migrating: `pmp doctor` `schema version`, or
`SELECT MAX(version) FROM refinery_schema_history;` (read-only; **don't**
edit the DB). `pmp doctor` reads read-only and never migrates.

---

## 5. Portable snapshots (`pmp snapshot`)

Independent of DB-file backup. `pmp snapshot export [--output <path>]` →
one **versioned JSON** (`schema: "pmp.snapshot"`, `schema_version: 1`,
`pmp_version`, `exported_at`, **ids preserved**, every project/version/
task/note/dependency/summary); default `<data dir>/exports/pmp-snapshot-<t>.json`;
atomic write. `pmp snapshot import <path> [--replace]` → **one transaction**;
**store must be empty** unless `--replace` (overwrites everything); rejects
unknown `schema`, **`schema_version` above what this build reads**,
malformed JSON, **dangling references**, **cross-version/cross-project
dependencies**, **dependency cycles**; on any error **nothing changes**;
`agent_runs`, `backups/`, `exports/`, `runs/`, logs and `config.toml` are
**not** in the snapshot (agent-run history isn't portable; configure ACP
again). Not a substitute for a full `pmp.db` copy for DB rollback, but great
for moving between machines / a second backup. See `pmp snapshot --help`.

---

## 6. `config.toml` on upgrade

No migration needed. `config.toml` is optional; unknown keys/wrong types are
ignored with warnings; previously-existing keys keep meaning. 1.0.0 **adds**
`[mcp]`, `[agent]`, `[database]`, `[logging]`, `[agents.<name>]`,
`[appearance.*]`
(0.6.x already had `[appearance]`/`[database]`/`[logging]` partially —
`pmp config list` shows what's effective; `pmp config` can rewrite preserving
comments). Env overrides unchanged + new `PMP_MCP_TIMEOUT_SECS` and
`PMP_AGENT_IDLE_TIMEOUT_SECS` (the 120 s idle close of a finished agent session
is new; set `[agent] idle_timeout_secs = 0` to keep the old behavior). `theme.toml`
still works. **`pmp agents setup`** creates `[agents.*]`. Keep credentials
in `agents.<name>.env`, `0600`, untracked. See
[CONFIGURATION.md](CONFIGURATION.md).

---

## 7. Roll back

Schema 8 can't be read by 0.6.x. To return to 0.6.x:

```bash
# stop all pmp
cp -a ~/pmp.db.bak-0.6.x ~/.local/share/pmp/pmp.db        # or restore backups/…
rm -f ~/.local/share/pmp/pmp.db-wal ~/.local/share/pmp/pmp.db-shm
# reinstall PMP 0.6.x
```

or restore `~/pmp-data-backup-0.6.x`, or `pmp snapshot import` into a fresh
0.6.x store (with the old binary; snapshot must not contain 1.0-only data;
`agent_runs` aren't in snapshots anyway). Automatic `backups/pmp-pre-…-to-8-…`
copies are schema-6/7 DBs you can restore to run 0.6.x again. Keep your
manual backup until you've verified 1.0.0.

---

## 8. Troubleshooting

| Symptom | What to do |
|---|---|
| `migration failed (…); restored from backup at <path>` | DB restored; stop processes; keep backup; check `pmp doctor`; retry on fixed disk/permissions; report with `pmp.log`. |
| `migration failed … automatic restore also failed … backup is at <path>` | Stop all; restore `<path>` manually (remove `-wal`/`-shm`); verify `schema version`. |
| `cannot back up the database` / `cannot create backup directory` | Fix permissions/disk on `~/.local/share/pmp` + `backups/`; upgrade won't proceed without a backup. |
| `schema version` not 8 | Another `pmp` held a lock; ensure single writer; `pmp doctor`; reopen. |
| `journal mode` not `wal` | warn; usually fine; check DB not read-only. |
| `db_busy` | another process writing; wait/retry; tune `[database]`. |
| 0.6.x refuses to open | schema 8; restore pre-1.0 backup. |

See [CONFIGURATION → `pmp doctor`](CONFIGURATION.md#pmp-doctor),
`pmp doctor`, `pmp snapshot`, `pmp config`, `pmp agents test`.

---

See also [MCP-1.0.md](MCP-1.0.md) · [CONFIGURATION.md](CONFIGURATION.md) ·
[`help.txt`](../help.txt) · [`README.md`](../README.md) ·
[`CHANGELOG.md`](../CHANGELOG.md).
