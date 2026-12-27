# Changelog

## [1.0.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.6.1...pmp-v1.0.0) (2026-12-18)


### ⚠ BREAKING CHANGES

* Add ACPs and improve MCP tools ([#44](https://github.com/dtorrensf/pmp/issues/44))

### Features

* Add ACPs and improve MCP tools ([#44](https://github.com/dtorrensf/pmp/issues/44)) ([31072d4](https://github.com/dtorrensf/pmp/commit/31072d4a43461c21ad135b929cd713f4d380e98d))

## [0.6.1](https://github.com/dtorrensf/pmp/compare/pmp-v0.6.0...pmp-v0.6.1) (2026-11-22)


### Bug Fixes

* Move description cursos ([#42](https://github.com/dtorrensf/pmp/issues/42)) ([a17a8ae](https://github.com/dtorrensf/pmp/commit/a17a8aedffed9573c26c3e3cedf796d7870e8082))

## [0.6.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.5.0...pmp-v0.6.0) (2026-11-17)


### Features

* Adds version management and improves UI components ([#40](https://github.com/dtorrensf/pmp/issues/40)) ([8864ef1](https://github.com/dtorrensf/pmp/commit/8864ef11cf2e0ce464db2d79499a7f182c6e5f40))

## [Unreleased]

### Added

- Reopen a closed agent session from the TUI (C26): terminal retained runs can
  be resumed from the history overlay or saved history view with `r` over
  their existing worktree. PMP restores the conversation with `session/load`,
  reconnects the same project/run MCP server, reapplies the saved model when
  available (warning otherwise), records a resume marker and keeps the
  historical transcript. The row stays terminal/retained until the first
  follow-up moves it to `running`/`active`, new turns start at turn 1, and
  closing without a follow-up writes no note.
- Cross-platform data directory (CI-1): `PMP_DATA_DIR` pins the complete PMP
  data directory, and the MCP server injected into ACP sessions receives it so
  parent and child always open the same database on Linux, macOS and Windows.
  Without it, PMP now uses the native platform data directory on macOS and
  Windows instead of pretending `XDG_DATA_HOME` applies there.
- Project and version statistics (M6): the MCP tools `get_project_stats` and
  `get_version_stats`, plus the resources `pmp://projects/{id}/stats` and
  `pmp://versions/{id}/stats`, report task counts by status and priority,
  completion percentage, todo tasks ready vs blocked by dependencies, the
  pending tasks with the most dependents (bottlenecks) and the last 14 days of
  completed work. The TUI dashboards reuse the same calculations.
- Release notes (R3): `pmp release-notes <version_id> [--summary <id>] [--output <path>]`
  and the MCP tool `export_release_notes` generate a clean Markdown document
  with an executive summary, version metrics (M6), completed changes, remaining
  work and a Changelog entry from a version and its compacted summary chain.
- Human validation vs agent self-evaluation: the MCP server injected into an
  ACP run now receives `--run-id`/`--task-id` and rejects `done` for that task
  with `completion_requires_user`, keeping it `in_progress` and the session
  open. External MCP writers keep the normal `done` rules, but a task with a
  `running` PMP run returns `task_has_active_run` without changing state.
  Marking a task done from the TUI closes its session first: orderly close
  when waiting, or a confirmation that explains the cancellation when a turn
  is still running; rejecting it changes nothing. In the agent panel, `y`
  accepts an idle live session on an `in_review` task: it closes the session
  with the same deferred-done path and marks the task `done` as an explicit
  user action, still refusing incomplete dependencies; it is ignored in the
  follow-up composer and in other panel modes, and headless/MCP flows keep
  their existing rules.
- Idle ACP sessions close themselves after 120 s waiting for a reply
  (`[agent] idle_timeout_secs`, `0` disables; `PMP_AGENT_IDLE_TIMEOUT_SECS`).
  The strip and the detail show the countdown, any draft or focused composer
  pauses it, `o` keeps that wait open, and a follow-up cancels it. Idle closes
  reuse the orderly close: process reaped, one closing note, run finished,
  worktree and branch retained; an idle close is not a cancellation. Ctrl+d
  closes a waiting session from the status strip too, and starting another
  task asks before closing the idle session. A session running a turn is never
  closed automatically.
- Full-screen agent detail: the session is no longer a popup but a screen
  with a task breadcrumb, and Output is a conversation attributed per
  participant (PMP, agent, agent thinking, you, system) with labels, markers
  and theme styles that survive `NO_COLOR` and `PMP_ASCII`. The follow-up
  composer shows focus, draft and queue state; `Esc` returns without stopping
  the agent and keeps the draft. Live sessions and saved JSONL transcripts use
  the same representation, and older transcripts stay readable.
- Form assistance (C20): Ctrl+a in the project, version and task forms
  opens a conversational ACP agent over the current draft. It proposes a
  structured `pmp-proposal` block that PMP validates with the normal form
  rules and shows as a diff; Ctrl+y applies it to the form, Esc cancels without
  touching manual edits, and saving still goes through the usual Ctrl+S use
  case. Assistant sessions use the configured agent profile and model picker
  but receive no PMP MCP server, so they cannot create or modify records.
- Thinking hidden by default in the agent detail: the Output tab filters the
  agent's reasoning (`AGENT · THINKING`) from live sessions and saved
  transcripts, shows a compact count of the hidden blocks and keeps the
  user-facing answers in the foreground. `t` toggles the thinking (`t thinking`
  / `t hide thinking` in the legend); when visible its body renders muted and
  italic, apart from the answers. The filter is view-only: the JSONL transcript
  and the closing note keep every block, and scroll/tail-follow run on the
  filtered text.

### Fixed

- Honor `XDG_CONFIG_HOME` on macOS and Windows as documented, so `pmp config`,
  `pmp agents setup`, `pmp doctor` and the TUI resolve the same isolated
  `config.toml` on every platform. Mark the POSIX SIGTERM signal test as
  Unix-only.

### Security

- Upgrade `rusqlite` to 0.43 and `refinery` to 0.10, which move the bundled
  SQLite to `libsqlite3-sys` 0.40 and fix RUSTSEC-2026-0459 (uninitialised
  page-cache memory). The resulting dependency tree raises the declared
  **MSRV to 1.92**.
- Upgrade `rmcp` to 3.13 with `default-features = false`, fixing
  RUSTSEC-2026-0457 and RUSTSEC-2026-0462 and dropping the unmaintained
  `chrono` (RUSTSEC-2026-0543) from the graph. The server implements MCP
  `2026-07-28` `subscriptions/listen` alongside the legacy
  `resources/subscribe`, and advertises the `2026-07-28` result shape
  (`resultType`, cache hints) to peers that request it.
- `cargo audit --deny warnings` runs over the final lock without any ignored
  advisory, and `.cargo/audit.toml` is the only place where a future
  exception may be justified with a review date.

### Build

* Run the test suite on Linux and Windows (R1) and keep the format, clippy
  and coverage gates on Linux. A pinned job verifies the declared **Rust 1.92
  MSRV**, and a supply-chain job audits advisories plus every dependency
  license against the AGPL-3.0 allowlist.

### Performance

* Load the dependency counters of a whole `list_tasks` or `list_ready_tasks`
  page with one aggregated query (M9) instead of two queries per task, keeping
  the same output and cutting the work done under the database lock.
* Make `list_version_summaries` a light listing (M10): each entry has id,
  version, dates and a 280-character excerpt instead of the full
  `snapshot_json`, so pages no longer approach the response limit; the full
  record stays available through `read_version_summary`.

### Features

* Keep ACP sessions open between turns: follow-ups from the agent panel (**i** + **Enter**) start a new turn or queue while the agent works, the panel distinguishes starting, running, waiting permission, waiting reply, cancelling and closed, **Ctrl+x** cancels only the current turn and **Ctrl+d** closes the session. One `agent_runs` row now covers the whole session and its closing note is written once.
* Version the agent transcripts as JSONL v2: every line records the run id, turn, UTC timestamp, actor (`pmp`, `user`, `agent`, `system`), type and payload, with the profile's secret `env` values redacted. Older bare `session/update` transcripts remain readable, notes keep only the agent's text and the panel labels the participants.
* Add ACP model selection: PMP keeps the `configOptions` announced by `session/new`, offers a picker with `Agent default` and the models of category `model` before the first prompt, applies the choice with `session/set_config_option` and records the effective model in `agent_runs.model`. Profiles accept an optional `model`, `pmp task run --model <id>` overrides it per run, follow-ups keep the selection, and an unavailable model fails clearly before any prompt.
* Keep ACP task notes short and clean: the closing note is compacted to at most 2 KiB under `Result`/`Changes`/`Verification`/`Next` from the `pmp-summary` block the prompt asks for (deterministic parsing plus a bounded fallback, no extra LLM call), references the run and transcript, and permission decisions are recorded in the transcript instead of as task notes. The implementation prompt now asks `add_task_note` only for milestones, decisions and verification, never to repeat the closing summary.

### Documentation

* Document the public **MCP 1.0 contract** (tools, resources, prompts, error codes) in `docs/MCP-1.0.md`.
* Document **`config.toml`** and **ACP agent profiles** in `docs/CONFIGURATION.md`; `pmp agents setup`/`test`, `pmp config`, `pmp doctor`, secrets, permissions.
* Add **migration guide from PMP 0.6.x** in `docs/MIGRATION-1.0.md`: safe upgrade, automatic pre-migration backup, schema migrations, `pmp snapshot`, rollback.
* Expand `help.txt` and `README.md`; verify in tests that `help.txt` matches the binary's real subcommands.

### Features

* Add the `create_tasks_batch` MCP tool: plan a whole version (new tasks with keys and dependencies on each other or on existing tasks of the version) in one atomic transaction. Any invalid element, including a dependency cycle, rolls back the whole batch and the error reports its `index` and code.
* Add version compaction: freeze a released version into a summary snapshot, review it from the TUI and export it as Markdown with Mermaid charts.
* Add a semantic visual theme: a single source of truth for colors with `NO_COLOR` and `PMP_THEME` support.
* Add shared visual primitives (glyph set, badges, progress bars and empty states) with an ASCII fallback via `PMP_ASCII`.
* Add subtle motion: eased progress gauges and bars, a braille spinner next to in-progress tasks, toasts that slide in, a short celebration when a version reaches 100% or is compacted, and a `PMP_REDUCED_MOTION` switch to turn it all off.
* Add a top bar with the app version, a centered breadcrumb of the current context and the update badge. The terminal window title follows the breadcrumb and is restored on exit.
* Add `pmp config` to inspect every effective configuration value with the layer that produced it and to edit `config.toml` preserving comments and format, without starting the TUI or the MCP server. Agent profile `env` secrets are hidden and cannot be edited through the command.
* Prefill the new project's working directory with the directory `pmp` was started from, so creating a project no longer needs typing the checkout path by hand. Editing a project always shows its saved directory.
* Back up `pmp.db` automatically before applying pending migrations, restoring the copy (and naming its path) when a migration fails.
* Add `pmp snapshot export`/`import`: a portable, versioned JSON dump of every project, version, task, note, dependency and summary, validated and imported in one transaction. Imports preserve ids and require an empty store unless `--replace` is given.

## [0.5.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.4.1...pmp-v0.5.0) (2026-10-25)


### Features

* Implement version management features and scrolling enhancements ([#34](https://github.com/dtorrensf/pmp/issues/34)) ([4180510](https://github.com/dtorrensf/pmp/commit/4180510e87366889a0f54851d680b80eb1846533))

## [0.4.1](https://github.com/dtorrensf/pmp/compare/pmp-v0.4.0...pmp-v0.4.1) (2026-10-17)


### Bug Fixes

* Test implementation ([#27](https://github.com/dtorrensf/pmp/issues/27)) ([491cf63](https://github.com/dtorrensf/pmp/commit/491cf63d2a1361f17d6feb4b57578ce58ec0beab))

## [0.4.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.3.0...pmp-v0.4.0) (2026-10-17)


### Features

* Add comment on README ([#25](https://github.com/dtorrensf/pmp/issues/25)) ([ce289e3](https://github.com/dtorrensf/pmp/commit/ce289e3d47596e257654523ed5f7115b55a9354b))

## [0.3.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.2.0...pmp-v0.3.0) (2026-10-12)


### Features

* Add version and help options to CLI ([#19](https://github.com/dtorrensf/pmp/issues/19)) ([71bcebc](https://github.com/dtorrensf/pmp/commit/71bcebc1ff6fa764109ae8eb45911adcda531198))
* Version and help commands ([#20](https://github.com/dtorrensf/pmp/issues/20)) ([beb7fe4](https://github.com/dtorrensf/pmp/commit/beb7fe48082faafef3779506ced3cc0b80e391ff))

## [0.2.0](https://github.com/dtorrensf/pmp/compare/pmp-v0.1.0...pmp-v0.2.0) (2026-10-12)


### Features

* Add release docs and config ([889168e](https://github.com/dtorrensf/pmp/commit/889168e660ee2ef6bd0b66c5ca762a5a83e62c1c))
* Add repository real address ([b1c5ee9](https://github.com/dtorrensf/pmp/commit/b1c5ee9b340d3ed853e2debd5db95d15b07658a8))
* Enable CI workflow ([cc2743f](https://github.com/dtorrensf/pmp/commit/cc2743f0998bd02d6c860ae5dccaa64d7dde0d3d))
* First version commit ([cc42de7](https://github.com/dtorrensf/pmp/commit/cc42de7f4f128d03c7b7f63c3ad08e7657cc8acf))


### Bug Fixes

* Chore bump version automation flow ([#11](https://github.com/dtorrensf/pmp/issues/11)) ([b3276fe](https://github.com/dtorrensf/pmp/commit/b3276fe80c438ae3d5943511ccae50d9e0889dc3))
* GH automerge workflow ([#13](https://github.com/dtorrensf/pmp/issues/13)) ([2a0b4f0](https://github.com/dtorrensf/pmp/commit/2a0b4f01232e38d073479eb9c4373e741cc36db9))
* Remove automerge ([#15](https://github.com/dtorrensf/pmp/issues/15)) ([b315b72](https://github.com/dtorrensf/pmp/commit/b315b725cfbaf4a7fcace833b8c792e65c902488))
