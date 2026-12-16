-- When a person marked the capture problems of a meeting as reviewed.
-- NULL means not reviewed. Existing outcomes stay unreviewed.
ALTER TABLE recording_outcomes ADD COLUMN capture_reviewed_at TEXT;
