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
- Each skipped variant must name one complete type, including variants inside
  an array. The scan limits nesting to 32 arrays, 32 structures (including
  dictionary entries) and 64 containers. A field made up of consecutive
  variants ending in a basic value is still accepted at any depth. The scan
  handles that chain in constant space. If a scan fails, the ordinary decoder
  reports the unknown field as an error.
- The scan keeps one range per known code, at most nine. It decodes an earlier
  occurrence before replacing it, so a malformed one still fails the header
  and the last value still wins when all occurrences are valid.
- `src/message/fields.rs`: the match that stores a decoded field moves to
  `Fields::set`, so that both decoders share it. Its arms are unchanged.
- `src/message/mod.rs`, `src/connection/socket/mod.rs`: both places that decode
  the fields of a received message use `EncodedFields`. The socket returns
  `Missing file descriptors` when a message needs more descriptors than the
  handshake left buffered.
- `src/message/header.rs`: unknown flags are dropped, not refused.

A header with known fields only is decoded as before. Code 0, which the
specification calls invalid, is still an error, as in 6.9.0.

Not covered: full validation of skipped values, direct serde decoding of
`Header`, and unknown message types. Arrays without variants can be skipped
by length, and unknown values such as file descriptor handles are never
resolved.

Guard: `cargo test --locked -p portald --test unknown_header_field` covers
both byte orders, unknown fields and flags, malformed signatures, nesting,
duplicate fields and descriptor accounting through the public `ReadHalf`.

Remove this copy when accesskit_unix and atspi accept zbus 6.9.0 or newer.
