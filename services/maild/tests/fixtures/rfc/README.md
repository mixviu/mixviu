# RFC JSON fixtures

Source: the published RFC Editor plain-text editions of [RFC 8620](https://www.rfc-editor.org/rfc/rfc8620.txt) and [RFC 8621](https://www.rfc-editor.org/rfc/rfc8621.txt). Line numbers below are 1-based physical lines, including page headers and form feeds.

Copyright (c) 2019 IETF Trust and the persons identified as the document authors. All rights reserved. RFC text is subject to the IETF Trust Legal Provisions (https://trustee.ietf.org/license-info/). Code components extracted from these documents are licensed under the Simplified BSD License described in Section 4.e of those provisions and are provided without warranty.

`mailcraft-jmap-types` covers RFC 8620/8621 only; it does not decode ContactCard. The contacts oracle is the `mailcraft-jmap` client and its stand-in. `mailcraft-dav` provides the CalDAV/CardDAV document oracle without sockets.

These are provisioned examples, not assertions of maild behaviour. Method examples remain arrays of invocations, not invented Request/Response envelopes. Ellipses are omitted rather than populated with invented records; abbreviated responses are not complete protocol responses.

For every fixture: remove RFC page furniture and blank layout lines, strip leading layout indentation, join wrapped JSON string lines with one space (without a space inside Session URL templates), and serialise parsed JSON with a final newline. The per-file notes identify all content edits; all other values are retained.

| File | RFC section; source start line | Content edits |
|---|---|---|
| `rfc8620-2.1-l742.json` | 8620 §2.1; 742–816 | line 758: add missing comma after mail capability; line 773: remove ellipsis and its preceding separator comma; line 776: remove ellipsis and its preceding separator comma; line 799: remove ellipsis and its preceding separator comma; line 811: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 814: join wrapped string continuation (no space for Session URL templates; one space otherwise); remove trailing separator comma(s) adjacent to omitted ellipsis; line 772: remove comma before omitted ellipsis; line 798: remove comma before omitted ellipsis |
| `rfc8620-3.3.1-l961.json` | 8620 §3.3.1; 961–973 | None |
| `rfc8620-3.4.1-l1017.json` | 8620 §3.4.1; 1017–1035 | None |
| `rfc8620-5.7-l2867.json` | 8620 §5.7; 2867–2887 | None |
| `rfc8620-5.7-l2925.json` | 8620 §5.7; 2925–2958 | line 2956: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 2955: remove comma before omitted ellipsis |
| `rfc8620-5.7-l2979.json` | 8620 §5.7; 2979–2996 | line 2993: correct 360 to 3600 to retain the server-set estimate from the preceding get (the example says only keywords change) |
| `rfc8620-5.7-l3000.json` | 8620 §5.7; 3000–3009 | None |
| `rfc8620-5.7-l3035.json` | 8620 §5.7; 3035–3044 | None |
| `rfc8620-5.7-l3056.json` | 8620 §5.7; 3056–3068 | None |
| `rfc8620-5.7-l3093.json` | 8620 §5.7; 3093–3110 | None |
| `rfc8620-5.7-l3114.json` | 8620 §5.7; 3114–3129 | line 3128: replace null added with the empty array required by section 5.6 |
| `rfc8620-5.7-l3147.json` | 8620 §5.7; 3147–3156 | None |
| `rfc8620-5.7-l3163.json` | 8620 §5.7; 3163–3180 | line 3179: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3178: remove comma before omitted ellipsis |
| `rfc8621-4.1.2.3-l1558.json` | 8621 §4.1.2.3; 1558–1562 | None |
| `rfc8621-4.1.2.4-l1659.json` | 8621 §4.1.2.4; 1659–1667 | None |
| `rfc8621-4.2.1-l2432.json` | 8621 §4.2.1; 2432–2440 | line 2432: add required accountId abc to match the response at line 2445 |
| `rfc8621-4.2.1-l2444.json` | 8621 §4.2.1; 2444–2492 | None |
| `rfc8621-4.4.2-l2767.json` | 8621 §4.4.2; 2767–2777 | None |
| `rfc8621-4.10-l3237.json` | 8621 §4.10; 3237–3296 | None |
| `rfc8621-4.10-l3332.json` | 8621 §4.10; 3332–3402 | line 3339: remove ellipsis and its preceding separator comma; line 3350: remove ellipsis and its preceding separator comma; line 3371: remove ellipsis and its preceding separator comma; line 3396: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3397: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3399: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3398: remove comma before omitted ellipsis |
| `rfc8621-4.10-l3426.json` | 8621 §4.10; 3426–3433 | None |
| `rfc8621-4.10-l3437.json` | 8621 §4.10; 3437–3445 | line 3444: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3443: remove comma before omitted ellipsis |
| `rfc8621-4.10-l3483.json` | 8621 §4.10; 3483–3502 | None |
| `rfc8621-4.10-l3506.json` | 8621 §4.10; 3506–3525 | line 3513: remove ellipsis and its preceding separator comma |
| `rfc8621-4.10-l3550.json` | 8621 §4.10; 3550–3582 | line 3576: join wrapped string continuation (no space for Session URL templates; one space otherwise) |
| `rfc8621-4.10-l3593.json` | 8621 §4.10; 3593–3606 | line 3605: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3604: remove comma before omitted ellipsis |
| `rfc8621-4.10-l3625.json` | 8621 §4.10; 3625–3685 | line 3670: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3675: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3676: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3677: join wrapped string continuation (no space for Session URL templates; one space otherwise); line 3678: join wrapped string continuation (no space for Session URL templates; one space otherwise) |
| `rfc8621-4.10-l3706.json` | 8621 §4.10; 3706–3720 | line 3719: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3718: remove comma before omitted ellipsis |
| `rfc8621-4.10-l3727.json` | 8621 §4.10; 3727–3739 | None |
| `rfc8621-4.10-l3763.json` | 8621 §4.10; 3763–3784 | line 3783: remove ellipsis and its preceding separator comma; remove trailing separator comma(s) adjacent to omitted ellipsis; line 3782: remove comma before omitted ellipsis |
