-- Migration 4 (Phase 3, docs/PHASE3.md): task labels (the human's questions from the app's ask
-- mode are tasks labelled "question"), inbox items the human dismissed in the app, and the note
-- the human may give with an approval decision.

ALTER TABLE tasks ADD COLUMN labels TEXT NOT NULL DEFAULT '[]';   -- JSON array of lowercase labels
ALTER TABLE inbox ADD COLUMN dismissed_at TEXT;                    -- set: hidden from briefings
ALTER TABLE approvals ADD COLUMN note TEXT;                       -- the human's note on the decision
