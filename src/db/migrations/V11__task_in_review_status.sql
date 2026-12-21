-- Add the `in_review` status to tasks: once an ACP agent finishes a turn
-- successfully PMP moves the task there while the user reviews and validates
-- the worktree, then the user marks it done.
--
-- SQLite cannot alter a CHECK constraint, so `tasks` is rebuilt with the new
-- CHECK. With foreign_keys ON, dropping a parent table performs an implicit
-- DELETE that cascades into its children. `task_dependencies`, `task_notes`
-- and `agent_runs` reference `tasks`, so every child is staged in a temporary
-- table and restored after the rebuild. Existing tasks keep their status.
--
-- Runs as a single refinery transaction.

CREATE TABLE tmp_agent_runs AS SELECT * FROM agent_runs;
CREATE TABLE tmp_task_dependencies AS SELECT * FROM task_dependencies;
CREATE TABLE tmp_task_notes AS SELECT * FROM task_notes;
DROP TABLE agent_runs;
DROP TABLE task_notes;
DROP TABLE task_dependencies;

CREATE TABLE tmp_tasks AS SELECT * FROM tasks;
DROP TABLE tasks;

CREATE TABLE tasks (
    id           INTEGER PRIMARY KEY,
    project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    version_id   INTEGER NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    status       TEXT NOT NULL CHECK (status IN ('todo','in_progress','in_review','done')),
    priority     INTEGER NOT NULL CHECK (priority BETWEEN 1 AND 3),
    created_at   TEXT NOT NULL DEFAULT (datetime('now')),
    completed_at TEXT
);
INSERT INTO tasks (id, project_id, version_id, name, description, status, priority, created_at, completed_at)
SELECT id, project_id, version_id, name, description, status, priority, created_at, completed_at
FROM tmp_tasks;
DROP TABLE tmp_tasks;

CREATE INDEX idx_tasks_project ON tasks(project_id);
CREATE INDEX idx_tasks_status  ON tasks(status);
CREATE INDEX idx_tasks_version ON tasks(version_id);

CREATE TABLE task_dependencies (
    task_id       INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    depends_on_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, depends_on_id),
    CHECK (task_id <> depends_on_id)
);
INSERT INTO task_dependencies (task_id, depends_on_id)
SELECT task_id, depends_on_id FROM tmp_task_dependencies;
DROP TABLE tmp_task_dependencies;
CREATE INDEX idx_deps_depends ON task_dependencies(depends_on_id);

CREATE TABLE task_notes (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
INSERT INTO task_notes (id, task_id, content, created_at)
SELECT id, task_id, content, created_at FROM tmp_task_notes;
DROP TABLE tmp_task_notes;
CREATE INDEX idx_task_notes_task_id ON task_notes(task_id);

CREATE TABLE agent_runs (
    id              INTEGER PRIMARY KEY,
    task_id         INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_profile   TEXT NOT NULL,
    session_id      TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('running', 'finished', 'failed', 'cancelled')),
    started_at      TEXT NOT NULL DEFAULT (datetime('now')),
    finished_at     TEXT,
    stop_reason     TEXT,
    summary         TEXT,
    transcript_path TEXT,
    repository_path TEXT,
    workspace_path  TEXT,
    workspace_branch TEXT,
    base_commit     TEXT,
    cleanup_state   TEXT
        CHECK (cleanup_state IS NULL OR cleanup_state IN ('active', 'retained', 'removed', 'branch_removed')),
    model           TEXT
);
INSERT INTO agent_runs (id, task_id, agent_profile, session_id, status, started_at,
    finished_at, stop_reason, summary, transcript_path, repository_path,
    workspace_path, workspace_branch, base_commit, cleanup_state, model)
SELECT id, task_id, agent_profile, session_id, status, started_at,
    finished_at, stop_reason, summary, transcript_path, repository_path,
    workspace_path, workspace_branch, base_commit, cleanup_state, model
FROM tmp_agent_runs;
DROP TABLE tmp_agent_runs;
CREATE INDEX idx_agent_runs_task ON agent_runs(task_id, started_at DESC, id DESC);
