# Font discovery specimen — never merge

This branch is a disposable discovery lab. No PR, production install or gold.
The library and CPU probe are an initial specimen, not a release capability.

The miss-only fallback route is stopped: if the selected primary already
covers Han, `FontProvider::font_for` cannot replace it for the UI language.
This does not reject script itemisation before font selection or other
bounded integrations. Those require another design and evidence.

The worker scans explicit user, XDG and system directories. Each result is an
immutable generation. Duplicate family/style/stretch/weight picks the first
directory and lexical path; collection indices survive registration. Removed
or replaced files are visible only after a new worker scan and consumer reset.
The prototype preloads a bounded policy working set, sharing collection bytes.
This deliberately measures admission limits before adding asynchronous demand
loading. Font metadata discovery itself is not memory capped.

Policy is keyed by role, script and UI language. The egui adapter tests full
cluster coverage; that does not prove GSUB, joining or emoji composition.
The cosmic adapter uses the same policy and explicit locale with a restricted
database. It must also be constructed on the worker. Caps default to 12 faces
and 128 MiB of shared file bytes as experimental knobs, not release budgets.
They do not cap decoded glyph memory or atlas memory.

Run `cargo run -p font-discovery-lab -- ja 'Noto Sans'` through CBC only.
The first scan has unknown OS page-cache state; the second is warm. The probe
reports CPU text layout and texture upload bytes, not GPU allocation bytes.
It cannot establish script correctness, desk RSS, atlas caps or family-switch
texture lifetime. No synthetic fixture is called a captured oracle.

Outstanding: toolkit/scene/decor wiring, native desk captures, independent
whole-specimen survey, bounded atlas strategy and the actual CJK-heavy load.
Han primary-font coverage and previously discovered faces can bypass fallback
policy; language changes require a fresh engine font generation. Arbitrary
selected primary fonts which cover Han still need a shaping-level solution.
