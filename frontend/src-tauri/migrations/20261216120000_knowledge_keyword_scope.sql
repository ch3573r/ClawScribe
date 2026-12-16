-- Keyword index with the meeting as an indexed column, so a question about
-- selected meetings is matched inside the index instead of across the library.
-- The column has weight 0 in the rank, so scores stay those of text and speaker.
-- Up to 100,000 transcript rows are indexed here. Larger libraries are filled
-- in small batches after start (knowledge::keyword_index), resuming
-- after the last finished batch if the app closes.
ALTER TABLE knowledge_settings ADD COLUMN keyword_backfill_after INTEGER;
DROP TRIGGER knowledge_source_delete;
DROP TRIGGER knowledge_transcript_insert;
DROP TRIGGER knowledge_transcript_delete;
DROP TRIGGER knowledge_transcript_update;
DROP TABLE knowledge_fts;
CREATE VIRTUAL TABLE knowledge_fts USING fts5(
    transcript_id UNINDEXED, source_id UNINDEXED, text, speaker, scope,
    tokenize = 'unicode61 remove_diacritics 0'
);
INSERT INTO knowledge_fts(knowledge_fts, rank) VALUES ('rank', 'bm25(1.0, 1.0, 1.0, 1.0, 0.0)');
INSERT INTO knowledge_fts(rowid,transcript_id,source_id,text,speaker,scope)
    SELECT rowid,id,'meeting:' || meeting_id,transcript,speaker,'m' || lower(hex(meeting_id))
    FROM transcripts WHERE (SELECT count(*) FROM transcripts) <= 100000;
UPDATE knowledge_settings SET keyword_backfill_after = (SELECT min(rowid) - 1 FROM transcripts)
    WHERE (SELECT count(*) FROM transcripts) > 100000;

-- Meeting rows leave the index with their transcript rows. This removes any
-- remaining row of the meeting through the indexed column, not a full scan.
CREATE TRIGGER knowledge_source_delete BEFORE DELETE ON knowledge_sources
WHEN OLD.kind = 'meeting' BEGIN
    DELETE FROM knowledge_fts WHERE knowledge_fts MATCH 'scope:"m' || lower(hex(OLD.meeting_id)) || '"';
END;
CREATE TRIGGER knowledge_transcript_insert AFTER INSERT ON transcripts BEGIN
    UPDATE knowledge_sources SET revision=revision+1 WHERE meeting_id=NEW.meeting_id;
    INSERT INTO knowledge_fts(rowid,transcript_id,source_id,text,speaker,scope)
        VALUES (NEW.rowid,NEW.id,'meeting:' || NEW.meeting_id,NEW.transcript,NEW.speaker,'m' || lower(hex(NEW.meeting_id)));
END;
CREATE TRIGGER knowledge_transcript_delete AFTER DELETE ON transcripts BEGIN
    UPDATE knowledge_sources SET revision=revision+1 WHERE meeting_id=OLD.meeting_id;
    DELETE FROM knowledge_fts WHERE rowid=OLD.rowid;
END;
CREATE TRIGGER knowledge_transcript_update AFTER UPDATE OF
    id,meeting_id,transcript,speaker,timestamp,audio_start_time,audio_end_time,duration,word_timestamps_json ON transcripts
WHEN NEW.id IS NOT OLD.id OR NEW.meeting_id IS NOT OLD.meeting_id OR
    NEW.transcript IS NOT OLD.transcript OR NEW.speaker IS NOT OLD.speaker OR
    NEW.timestamp IS NOT OLD.timestamp OR NEW.audio_start_time IS NOT OLD.audio_start_time OR
    NEW.audio_end_time IS NOT OLD.audio_end_time OR NEW.duration IS NOT OLD.duration OR
    NEW.word_timestamps_json IS NOT OLD.word_timestamps_json BEGIN
    UPDATE knowledge_sources SET revision=revision+1 WHERE meeting_id=OLD.meeting_id;
    UPDATE knowledge_sources SET revision=revision+1 WHERE meeting_id=NEW.meeting_id AND NEW.meeting_id != OLD.meeting_id;
    DELETE FROM knowledge_fts WHERE rowid=OLD.rowid;
    INSERT INTO knowledge_fts(rowid,transcript_id,source_id,text,speaker,scope)
        VALUES (NEW.rowid,NEW.id,'meeting:' || NEW.meeting_id,NEW.transcript,NEW.speaker,'m' || lower(hex(NEW.meeting_id)));
END;
