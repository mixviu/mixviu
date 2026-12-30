# Rio VT local patch

OSC 133 prompt-cell provenance: A/P set `StyleFlags::PROMPT`; B/C/D clear it.
SGR reset preserves this protocol flag independently of visual attributes.
The existing interned cell styles carry it through scroll and reflow; Term
uses it only for default-foreground text. Explicit SGR/OSC colours win.
Coverage: Viu `prompt_role_is_live_and_explicit_ansi_wins` feeds the real parser.
Retain this extension until upstream offers equivalent cell provenance.

Source: `raphamorim/rio` at
`932c1a7d9e07b4db5924f7a0dd689e823c3a1442`, `rio-vt/` only, MIT.
The root licence is included. Per-file source hashes and Git blobs are in
`provenance/rio-vt.json`.

The manifest materialises upstream workspace inheritance; sibling Rio
dependencies retain the same Git revision, versions and feature flags.
Viu still enables only `pty`. No new dependency or foreign-code exemption
is introduced; simdutf remains Viu debt under Fable D6.

Functional correction under Fable C1: `ClearMode::Above` must clear the
first row when the cursor is on the second row. Rio's zero-based row guard
was `cursor.row > 1`; it is now `cursor.row > 0`.
Viu's real-parser ED0/1/2 conformance assertions are preserved.
The native Gold and unpatched port both retain the first row after ED1.

Second C1 correction: widening a wrapped line must calculate its cursor
delta before clamping to the live viewport. `grow_columns` uses unbounded
temporary positions computed directly from the new column count. Grid row
storage is temporarily taken during reflow, so the position helper cannot
supply bounds at that point. Clamping early loses
the column when the merge target is in history and leaves the rejoined
text hidden above a blank live screen. Native Gold and the unmodified port
reproduce this after a 98→48→98 column resize with identical real Mix output.
The regression retains exact text, selection and final cursor assertions.
Security correction for RUSTSEC-2026-0430 (GHSA-m926-9wrf-jr8w, fixed upstream
in 0.5.29): a Kitty graphics command can name a file, a temporary file or
shared memory instead of carrying the picture. Rio opened what was named, and
removed a temporary file after checking only that its path contained
`tty-graphics-protocol`, so printed text could remove a file elsewhere. Term
draws no Kitty pictures, so `create_graphic_data` refuses every medium but
direct data with `EINVAL: unsupported medium` before it touches the path. The
two upstream tests of those media now expect the refusal.
Coverage: Viu `printed_text_cannot_open_or_remove_files` feeds the real parser.
Before Term draws such pictures, take upstream's checks (raphamorim/rio#1998).

All other imported Rust source is unchanged.

Exit path: upstream the correction, review a fixed Rio revision, remove
this local patch and repeat conformance and matched native captures.
