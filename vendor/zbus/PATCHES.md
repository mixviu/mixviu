# zbus 5.19.0

Base: crates.io `zbus` 5.19.0, archive SHA-256
`5db4be7c075cb421e4b7ee645541604239bd243ba7c357511f4ff3a74b555907`, from
https://github.com/z-galaxy/zbus. The registry source and its MIT licence are
retained; only the crate's own `Cargo.lock` is left out. The workspace selects
this copy through `[patch.crates-io]`.

## Why

RUSTSEC-2026-0724 (GHSA-pw6x-mf6v-82h4): zbus stops reading from its
connection when a message header has a field whose code it does not know, or a
flag it does not know. One message from any peer cuts the program off from the
bus. dbus-broker passes such fields on. Only zbus 6.9.0 has the fix, and
accesskit_unix and atspi require zbus 5.

## Changes

- `src/message/encoded_fields.rs` (new, not upstream code): finds the known
  fields when a header has unknown ones too, and decodes only those. Unknown
  values are skipped as bytes. Upstream 6.9.0 skips them with serde's
  `IgnoredAny`; zvariant 5 still decodes under that, so the handle of a file
  descriptor that did not come, or variants nested past its limit, would have
  failed the message all the same.
- `src/message/fields.rs`: the match that stores a decoded field moves to
  `Fields::set`, so that both decoders share it. Its arms are unchanged.
- `src/message/mod.rs`, `src/connection/socket/mod.rs`: both places that decode
  the fields of a received message use `EncodedFields`.
- `src/message/header.rs`: unknown flags are dropped, not refused.

A header with known fields only is decoded as before. Code 0, which the
specification calls invalid, is still an error, as in 6.9.0.

Not covered: `Header` decoded by a caller through serde, which nothing here
does, and an unknown message type, which the advisory does not mention.

Guard: `cargo test --locked -p portald --test unknown_header_field`.

Remove this copy when accesskit_unix and atspi accept zbus 6.9.0 or newer.
