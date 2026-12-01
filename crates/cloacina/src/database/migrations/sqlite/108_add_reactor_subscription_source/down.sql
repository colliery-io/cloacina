-- SQLite 3.35+ supports DROP COLUMN (the workspace already requires it).
ALTER TABLE reactor_trigger_subscriptions DROP COLUMN source;
