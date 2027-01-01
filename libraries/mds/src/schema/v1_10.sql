-- Delivery evidence belongs to one item, independent of its blob or mailboxes.
-- Older messages have no evidence. Never infer it from the stored headers.
ALTER TABLE mail_envelopes ADD COLUMN verified_from TEXT;
PRAGMA user_version = 11;
