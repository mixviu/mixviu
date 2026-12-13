# Remote files discovery specimen

## Charter

Novel work, disposable specimen. Question: which native remote-file route
preserves security, dependency policy and interactive throughput for Dopus?
Budget: one discovery day. Production starts no earlier than 22 December 2026,
after the coordinator obtains Fable's route decision and whole-specimen survey.
No production API, service, UI, deployment or fixture provisioning is derived here.

Oracle: generated localhost sshd keys, a generated TLS CA and leaf certificate,
10,000 six-byte files, and a 1,000,000,000-byte nonzero deterministic payload.
Successful uploads and downloads must match the payload byte for byte outside
the transfer timers. These are synthetic protocol/throughput fixtures, not a
capture of Mark's FileZilla workflows; that workflow oracle remains to capture.

## Specimens

- `a`: one persistent OpenSSH subsystem process, hand-written SFTP v3 framing,
  64 outstanding 32 KiB reads/writes. Names remain bytes. Listing includes size,
  modification time, mode and file type. Strict host-key verification.
- `b`: russh/russh-sftp, strict known-hosts callback, fixture key authentication,
  streamed file APIs. Defaults disabled to exclude aws-lc. `hash-sha1` enables
  hashed known-hosts support. No production OpenSSH configuration importer yet.
- `c`: SuppaFTP/rustls-ring, system roots plus the explicitly supplied fixture CA,
  binary transfers, explicit and implicit TLS, EPSV/PASV. LIST parser supplies
  names and listing metadata; SIZE/MDTM supplies file stat size/time.
- `fixture`: small synchronous pure-Rust FTP fixture using rustls. The inspected
  libunftp API supplied explicit TLS but no implicit TLS setting. This deliberately
  limited server supplies both modes; it is not suitable outside job-local tests.
- `measure`: 2 ms samples of aggregate RSS of a client and its children (thus
  includes OpenSSH for A), excluding the fixture and measurement wrapper.

Every client exercises mkdir, rename, delete, stat, both transfer directions,
and callback cancellation. Blocking operations have a job timeout; this does
not establish a production cancellation latency bound for stalled networks.

## Reproduce

Push this lab branch by refspec, then run each command through CBC at its exact
commit, using `mix ~/.viu/_bin/cbc-build.mix --commit SHA --` followed by:

```text
mix lab/remote-files/build.mix
mix lab/remote-files/run.mix
```

The build script prints full all-target cargo trees, Linux licence/build-helper
metadata, ELF dependencies and the lockfile. The run script builds in release
mode, creates job-local fixtures under `/tmp`, runs three rounds, verifies
untrusted CA and unknown/changed SSH host-key refusal, terminates its children
and removes its temporary files even on errors. Do not run this on a desk.

Candidate list/transfer times exclude connection setup. Baseline sftp and curl
operation wall times include setup, so report that distinction. Cache state is
not reset. This localhost experiment cannot establish WAN throughput, loss
recovery, reconnect semantics or production parity by itself.

The uncommitted `last.md` at the worktree root holds the survey handoff, actual
numbers and CBC log references. Lab code never lands.
