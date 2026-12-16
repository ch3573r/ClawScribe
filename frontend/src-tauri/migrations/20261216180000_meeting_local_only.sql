-- "Keep on this PC": presence of a row excludes the meeting from every
-- provider request, export, webhook delivery and assistant access that would
-- leave the PC. Keyed by the meeting ID without a foreign key so a running
-- recording can be marked by its recording ID, which becomes the meeting ID
-- when the recording is saved.
CREATE TABLE meeting_local_only (
    meeting_id TEXT PRIMARY KEY NOT NULL,
    set_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TRIGGER meeting_local_only_follows_delete
AFTER DELETE ON meetings
BEGIN
    DELETE FROM meeting_local_only WHERE meeting_id = OLD.id;
END;
