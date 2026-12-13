Offline fixtures authored for these tests. `payload` is plain text;
`SHA256SUMS.asc` is a real Ed25519 signature by the test-only public `KEY`,
whose primary fingerprint is BE4CCC306B11FEFDCB4DDE64EBB293F85B9DE8BD.
It deliberately differs from Mozilla's pin. No private key is retained.

`layout.tar.xz` contains an executable text placeholder and an icon placeholder
under `firefox/`, packed by Mix then encoded with xz. It contains no Mozilla code.
