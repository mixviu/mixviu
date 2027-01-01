# mail-parser 0.11.5: local patches

The workspace selects this fork through `[patch.crates-io]`. The upstream
revision and checksum are recorded in README.patch.md. The upstream licence
files and copyright notices are unchanged.

`src/parsers/message.rs` caps the MIME tree at depth 32 (root counts as one)
and 1,000 total parts (containers and leaves). These are maild's projection
limits. Multipart frames and embedded-message entries consume the same depth
budget. Decoded message parses inherit the depth and share the part counter with
their parent and siblings. This replaces the local 64-level embedded-message
truncation. Upstream's three-decoded-layer policy remains in effect.

`parse_checked` reports a limit separately from an unparseable message.
`parse` returns `None` for either refusal. `parse_headers` stops before the body
and preserves its start offset for header-only IMAP fetches.
The direct regression tests in `services/maild/tests/parser_nesting.rs` run with
`cargo test -p maild --test parser_nesting`.

`src/parsers/fields/date.rs` leaves line endings unread when consuming an
obsolete time zone. This preserves the following header after short zones
such as `Z` (UTC) or `UT`. Its date tests cover those forms, `-Z` and `EST`.
