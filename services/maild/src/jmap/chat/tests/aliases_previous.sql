-- SPDX-License-Identifier: MIT OR Apache-2.0
-- maild chat schema from a98800851.

CREATE TABLE IF NOT EXISTS mail_chats (
    chat_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'pair',
    peer_key TEXT NOT NULL,
    topic TEXT NOT NULL DEFAULT '',
    last_seq INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0,
    archived_seq INTEGER NOT NULL DEFAULT 0,
    newest_seq INTEGER NOT NULL DEFAULT 0,
    unread INTEGER NOT NULL DEFAULT 0,
    starred INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS mail_chats_standing
    ON mail_chats(peer_key) WHERE kind = 'pair' AND topic = '';
CREATE TABLE IF NOT EXISTS mail_chat_lines (
    chat_id TEXT NOT NULL REFERENCES mail_chats(chat_id),
    seq INTEGER NOT NULL,
    line_id TEXT NOT NULL,
    item_id TEXT UNIQUE REFERENCES item(id) ON DELETE SET NULL,
    mine INTEGER NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (chat_id, seq),
    UNIQUE (chat_id, mine, line_id)
);
CREATE TABLE IF NOT EXISTS mail_chat_box (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    container_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS mail_chat_stuck ON mail_chat_lines(chat_id,seq DESC)
    WHERE mine=1 AND state IN ('waiting','failed') AND item_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS mail_chat_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS mail_chat_links (
    chat_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS mail_chat_line_info (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, sender TEXT NOT NULL,
    sent_id TEXT NOT NULL, revision INTEGER, event TEXT, request TEXT,
    reason TEXT, copies INTEGER, PRIMARY KEY(chat_id,seq)
);
CREATE UNIQUE INDEX IF NOT EXISTS mail_group_request
    ON mail_chat_line_info(sent_id) WHERE request IS NOT NULL;
CREATE TABLE IF NOT EXISTS mail_chat_copies (
    chat_id TEXT NOT NULL, seq INTEGER NOT NULL, member_key TEXT NOT NULL,
    state TEXT NOT NULL, PRIMARY KEY(chat_id,member_key,seq)
);
CREATE INDEX IF NOT EXISTS mail_group_waiting
    ON mail_chat_copies(chat_id,member_key,seq) WHERE state='waiting';
