-- Metadata of every attempt to implement a task with an ACP agent.
-- The detailed protocol stream lives in a file under <data dir>/runs/;
-- transcript_path links the row to it without inflating SQLite.
-- Runs disappear with their task: they are part of its history.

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
    transcript_path TEXT
);
CREATE INDEX idx_agent_runs_task ON agent_runs(task_id, started_at DESC, id DESC);
