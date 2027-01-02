-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Only local delivery records an invitation. Leave existing mail untouched.
ALTER TABLE mail_envelopes ADD COLUMN invitation TEXT;
PRAGMA user_version = 13;
