<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# Native FTPS for remoted

Suppaftp 13.1.0 was rejected because its transfer finaliser reports 226 and 250 as the same success and drains the upload socket with a fixed one-second timeout. Its login traces the complete PASS line, and its log opt-out disables logging for every caller of the same log crate. [Suppaftp completion and control source](https://docs.rs/crate/suppaftp/13.1.0/source/src/sync_ftp/control.rs).

The remote library now owns a bounded byte codec and a blocking, sliced socket transport. It uses the workspace’s rustls, ring and public root store. It carries the exact FTP reply through transfer completion, keeps a private TLS session cache per control connection for data resumption, and writes PASS from a wipeable buffer. The FTP client emits no command or reply logging.

ProFTPD reads control commands through a Telnet line reader. The codec doubles outbound IAC there and leaves data-channel names untouched. MLSD and LIST each have a 64 MiB limit. The Unix LIST fallback selects the exact directory with CWD and no LIST argument. It fails closed on unrecognised records or ambiguous links, and can miss dot names. A private leaf needs a valid self-signature or a supplied issuer whose key verifies the leaf signature. Cancellation closes an interrupted transfer and requires reconnect. [ProFTPD Telnet control reader](https://fossies.org/linux/proftpd/src/netio.c).

## Client interop with ProFTPD

ProFTPD 1.3.9g with OpenSSL 4.1.1 refused the third protected data connection
when the client offered both TLS versions. The control handshake supplied two
TLS 1.3 tickets. ProFTPD supplied no replacements on the data connections and
rustls consumed each ticket once. The first upload then failed with
`ProtectionRequired`. [ProFTPD TLS implementation](https://github.com/proftpd/proftpd/blob/master/contrib/mod_tls.c), [rustls ticket behaviour](https://docs.rs/rustls/0.23.49/rustls/server/struct.ServerConfig.html#structfield.send_tls13_tickets).

The provider offers TLS 1.2 first, which can resume the same session repeatedly.
It retries the control handshake once with TLS 1.3 only on a protocol-version
alert. All data handshakes retain the version selected for that control session.

The opt-in client test passed against ProFTPD 1.3.9g with default data session
reuse. It completed at least six data transfers on one control session, including
listing, confirmed uploads, a full download and offset reads. The test takes an
absolute binary path in `REMOTE_FTPS_PROFTPD`, runs as an ordinary user and
prints the private daemon's TLS log on failure. With the variable unset, it
prints a skip and passes.

## Queue PR ProFTPD runs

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

The queue PR owns these publication and settlement proofs because they require durable queue state and recovery. They can run once that integration is available.
