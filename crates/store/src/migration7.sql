-- Migration 7 (Phase 5, docs/PHASE5.md): a terminal approval lets its command run once. used_at
-- is when the approved command ran; an approval with it set is spent.
ALTER TABLE approvals ADD COLUMN used_at TEXT;
