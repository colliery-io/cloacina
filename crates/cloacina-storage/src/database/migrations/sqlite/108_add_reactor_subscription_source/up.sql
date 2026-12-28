-- CLOACINA-T-1224: who made a reactor subscription row. 'package': the
-- reconciler, from a workflow's `triggers = [reactor(..)]` declaration; an
-- unload removes only these. 'api': `subscribe_workflow_to_reactor`. Rows that
-- exist were made by the API.
ALTER TABLE reactor_trigger_subscriptions
    ADD COLUMN source TEXT NOT NULL DEFAULT 'api';
