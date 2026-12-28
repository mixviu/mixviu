<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# Remoted FTPS dependency audit

The released suppaftp transfer API cannot provide the exact completion evidence required for the FTPS publication floor. This audit records the dependency decision and the real-daemon runs to execute once the provider can supply that evidence.

## Candidate

The candidate pin is `suppaftp = "=13.1.0"` with default features disabled and `rustls-ring` enabled. It is dual-licensed MIT or Apache-2.0, has no build script and requires Rust 1.88. The non-yanked release was published on 28 November 2026 from `6238c84db44921b3c76b19bfe81345ba315434cf`. The preceding major release was published on 17 November 2026. Releases are recent and the project has an active maintainer. The release archive SHA-256 is `4e378a4b12a2879eb3949d64f529ca1e6039cfe9d965d0015b2f647f18843e24`. [Release and packaged source](https://docs.rs/crate/suppaftp/13.1.0), [registry index](https://index.crates.io/su/pp/suppaftp).

The synchronous feature closure adds `secure` and rustls with `logging`, `std`, `tls12` and `ring`. `native-tls`, OpenSSL, AWS-LC and the async runtimes are outside that selection. The following are the prospective additions against the provider seam lockfile, checked from manifests and the index. Cargo has yet to resolve this graph on a builder.

| Prospective package | Licence | Role |
| --- | --- | --- |
| `suppaftp 13.1.0` | MIT or Apache-2.0 | FTP and FTPS client |
| `lazy-regex 3.6.2` | MIT | Cached regexes for FTP reply and listing formats |
| `lazy-regex-proc_macros 3.6.2` | MIT | Compile-time regex validation and expansion |

Both regex packages are pure Rust and have no build script. `lazy-regex` uses the existing `once_cell` and `regex` packages. Its macro crate uses the existing `proc-macro2`, `quote`, `regex` and `syn` 3 packages. Suppaftp's other direct dependencies are already represented by locked `jiff` 1, `log` 0.4, `thiserror` 2 and `rustls` 0.23. Ring 0.17 is the existing native-code dependency covered by the foreign allowlist. [Lazy regex manifest](https://docs.rs/crate/lazy-regex/3.6.2/source/Cargo.toml), [macro manifest](https://docs.rs/crate/lazy-regex-proc_macros/3.6.2/source/Cargo.toml), [suppaftp manifest](https://docs.rs/crate/suppaftp/13.1.0/source/Cargo.toml).

If adopted with that closure, the three new packages belong in `admitted` with `kind = "rust"` and `only = ["remote"]`. The existing ring entry covers ring. This documentation-only change adds no packages. The gate rejects admission entries for packages with no member using them. [Foreign code policy](foreign-code.md).

## Contract blockers

- **§3 and §10.6 require a 226.** `TransferStream::finish()` consumes the final reply. Its `complete_transfer()` maps both 226 and 250 to the same `Ok(())`. A caller cannot construct the required upload or unknown-size download evidence from that result. `custom_data_command()` exposes the preliminary reply. The completion parser and the control reader are private. The Tokio and smol variants also discard the final success status. The older 8.0.2 `finalize_retr_stream` and `finalize_put_stream` likewise accept both replies and return unit. [13.1.0 transfer API](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp/transfer_stream.rs), [control reader](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp/control.rs), [8.0.2 source](https://docs.rs/crate/suppaftp/8.0.2/source/src/sync_ftp/mod.rs).
- **§7 requires every network wait to use the step budget.** The synchronous upload finalizer sets its own one-second read timeout and loops draining the TCP socket. Drop calls the finalizer as well. The public API has no step-aware drain hook. A timeout on the underlying socket cannot account for the finalizer overriding it. [Transfer finalisation and drop](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp/transfer_stream.rs).
- **§8 and §10.3 require a wipeable password and trace-safe wire I/O.** `login()` copies the password into `Command::Pass`, and the control writer renders it into a string and traces the complete line. It traces incoming replies too. `custom_command()` also logs the supplied command and calls that control writer. The `no-log` feature enables `log/max_level_off`, which affects other users of the same resolved `log` package and would remove the required trace coverage. A provider needs a credential write with no logging or unwiped command copies, and response handling that contains any server echo. [Login and custom commands](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp.rs), [control I/O](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp/control.rs), [feature definition](https://docs.rs/crate/suppaftp/13.1.0/source/Cargo.toml).

The next candidate needs a supported or patched transfer API that preserves the final status, permits a deadline-aware close without a hidden drain, and allows wire logging to be suppressed for this client alone. The remoted provider traits already describe the needed evidence and deadlines.

## Real ProFTPD runs pending before merge

Use the private foreground loopback ProFTPD setup from fixture PR #1302 with `mod_tls`, a generated leaf and synthetic account. Run the candidate provider and production queue against it. Capture the attempt id, fixed result codes, mutation command counts and the directory state before and after each run. Record the ProFTPD version, TLS options and candidate head. Where commands are captured, restrict recording to the commands in the scenario and omit login traffic. Use distinct known byte contents and size and time values for the source, previous target, temporary and replacement entries. Reset the workspace between runs.

### §3 publication floor

| Run | Action and evidence |
| --- | --- |
| Absent target | Prove absence before upload. Observe the recorded adjacent `.part` name with eight random hex digits before the first byte. Observe protected binary `STOR`, data close, a 226 and confirmed temporary size. After the immediate target recheck, verify the rename, final size and absence of the temporary name. |
| Existing target | Hold the overwrite answer and verify zero upload bytes. Refuse and verify zero mutations. Repeat with approval bound to observed size and time and verify the finished target bytes. |
| Target changes | Change the target after approval and temporary-size verification. Verify the fresh check retains both names and asks again. |
| Rename onto existing target refused | Run with ProFTPD `AllowOverwrite off`. Verify both names are looked up again on one verified connection before exact target deletion. Observe the second rename and final checks. Repeat with the target changed, and with the temporary missing, wrong-sized or wrong-time. Each variation must retain the target. |
| Second rename refused | Refuse the second rename after the exact delete. Verify durable `replacement_deleted`, `needs_review`, both paths in the client result and the full upload at the temporary name. Count two rename requests and no further mutation. |
| Retry or cancellation | Cut an upload after bytes arrive. Verify cleanup uses only the exact recorded temporary name. Retry with a different `.part` from byte zero. Repeat with cleanup refused and verify that the leftover is visible. |
| Move | Verify source deletion is gated by final size and temporary absence in the same uninterrupted attempt. Cancel before publication or break the attempt and settle it. Verify the original source survives. |

### §4 publication settlement

Persist publication intent through the queue with the recorded temporary size and time and the target observation. Interrupt the attempt at publication and drive recovery through reconnect. Stage each pair of remote names with the indicated sizes and times before the recovery read. For the lost-reply case, interrupt the client after ProFTPD applied the mutation and before the client recorded its reply. Assert the resulting state and server files. Count mutation requests across reconnects.

| Temporary | Final | Expected result |
| --- | --- | --- |
| Gone | Recorded size and recorded time when known | `done`. For a move the source stays. |
| Gone | Different size or known time | `needs_review`. Repeat with only time different. |
| Present, recorded size | Absent or still as approved | Continue from the fresh target check. Observe zero new `STOR` commands. |
| Present, other size | Absent, as approved, or changed | Delete the exact temporary name and queue from zero. Check this row takes precedence over a changed target. |
| Present, recorded size | Changed | `needs_review` with both observations. |
| Gone | Absent | `failed` with manual retry possible and source intact. With a recorded agreed-target delete, `needs_review`. |
| Unreachable | Unreachable | Stay `publishing`, paused with `UNAVAILABLE`. Bring ProFTPD back and settle the actual pair of names. |

For source-delete recovery, run once with the server-side delete applied and once with the name still present. Expect `done` in both cases and record whether the source stayed. Verify no second delete request. Also check that an opaque 550 with no successful parent enumeration cannot establish absence or authorise a mutation.

These runs have not been executed. The builders lack ProFTPD and the audit head has no FTPS provider or queue integration to invoke.
