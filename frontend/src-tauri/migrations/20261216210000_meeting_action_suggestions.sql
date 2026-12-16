-- Open action items found in a meeting's saved notes that are neither saved
-- nor dismissed, so Open actions does not parse every meeting's notes on each
-- load. Derived data only: it is never archived, and a missing row is rebuilt
-- from the notes and the saved actions. The triggers drop a row whenever
-- either input changes or the meeting is deleted; a row written by another
-- parser version is ignored and rebuilt.
CREATE TABLE meeting_action_suggestions (
    meeting_id TEXT PRIMARY KEY NOT NULL,
    parser_version INTEGER NOT NULL,
    suggestions TEXT NOT NULL
);

CREATE TRIGGER meeting_action_suggestions_follow_notes_insert
AFTER INSERT ON summary_processes
BEGIN
    DELETE FROM meeting_action_suggestions WHERE meeting_id = NEW.meeting_id;
END;

CREATE TRIGGER meeting_action_suggestions_follow_notes_update
AFTER UPDATE OF result, meeting_id ON summary_processes
BEGIN
    DELETE FROM meeting_action_suggestions
    WHERE meeting_id IN (OLD.meeting_id, NEW.meeting_id);
END;

CREATE TRIGGER meeting_action_suggestions_follow_notes_delete
AFTER DELETE ON summary_processes
BEGIN
    DELETE FROM meeting_action_suggestions WHERE meeting_id = OLD.meeting_id;
END;

CREATE TRIGGER meeting_action_suggestions_follow_actions
AFTER UPDATE OF reviewed_actions, id ON meetings
BEGIN
    DELETE FROM meeting_action_suggestions
    WHERE meeting_id IN (OLD.id, NEW.id);
END;

CREATE TRIGGER meeting_action_suggestions_follow_delete
AFTER DELETE ON meetings
BEGIN
    DELETE FROM meeting_action_suggestions WHERE meeting_id = OLD.id;
END;
