-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Both bare and angle-bracketed Message-IDs are stored in existing sets.
CREATE INDEX mail_envelopes_by_message_id ON mail_envelopes(message_id, item_id)
    WHERE message_id IS NOT NULL;
PRAGMA user_version = 12;
