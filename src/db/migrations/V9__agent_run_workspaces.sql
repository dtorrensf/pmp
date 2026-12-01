-- Isolated Git worktree of each agent run (C22).
-- Every run works on its own branch and worktree created from the checkout's
-- HEAD; PMP keeps the metadata here so the work can be reviewed and cleaned up
-- explicitly. All columns stay NULL for runs that never got a workspace.
-- cleanup_state: active (in use) | retained (kept for review) |
-- removed (worktree deleted, branch kept) | branch_removed (both deleted).

ALTER TABLE agent_runs ADD COLUMN repository_path TEXT;
ALTER TABLE agent_runs ADD COLUMN workspace_path TEXT;
ALTER TABLE agent_runs ADD COLUMN workspace_branch TEXT;
ALTER TABLE agent_runs ADD COLUMN base_commit TEXT;
ALTER TABLE agent_runs ADD COLUMN cleanup_state TEXT
    CHECK (cleanup_state IS NULL OR cleanup_state IN ('active', 'retained', 'removed', 'branch_removed'));
