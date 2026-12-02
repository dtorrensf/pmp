-- Effective model of each agent run (C21).
-- The model is chosen after the session is created: from the profile's
-- optional `model`, the `--model` override or the TUI picker. NULL means the
-- agent did not announce a model selector or the run never selected one.

ALTER TABLE agent_runs ADD COLUMN model TEXT;
