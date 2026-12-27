-- CLOACINA-T-1307: the cursor of a trigger (COLLIERY-I-0700, D2-D5).
-- A trigger returns an opaque JSON value from each poll and gets it back on
-- the next. It is stored here, as JSON text, so every replica reads it and
-- it survives a restart. A fire saves it in the transaction that creates the
-- run; a skip saves it; a failed poll or a failed fire keeps the old value.
-- At most 64 KiB, checked by the scheduler. NULL: no cursor, and on cron
-- rows. ADD COLUMN only. Migration 109: the next free number after 108.
ALTER TABLE schedules ADD COLUMN trigger_cursor TEXT;
