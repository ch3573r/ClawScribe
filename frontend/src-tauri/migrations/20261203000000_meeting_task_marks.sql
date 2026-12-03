CREATE TABLE meeting_task_marks (
    id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT REFERENCES meetings(id) ON DELETE CASCADE,
    recording_id TEXT,
    start_seconds REAL NOT NULL CHECK (start_seconds BETWEEN 0 AND 604800),
    end_seconds REAL CHECK (end_seconds BETWEEN start_seconds AND 604800),
    text TEXT NOT NULL CHECK (length(text) BETWEEN 1 AND 2000),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK ((meeting_id IS NULL) <> (recording_id IS NULL))
);

CREATE INDEX meeting_task_marks_meeting
ON meeting_task_marks(meeting_id, start_seconds, created_at, id) WHERE meeting_id IS NOT NULL;

CREATE INDEX meeting_task_marks_recording
ON meeting_task_marks(recording_id) WHERE recording_id IS NOT NULL;

-- Save and recovery both use the durable recording ID as the meeting ID.
CREATE TRIGGER attach_recording_task_marks
AFTER INSERT ON meetings
BEGIN
    UPDATE meeting_task_marks
    SET meeting_id = NEW.id, recording_id = NULL
    WHERE recording_id = NEW.id;
END;
