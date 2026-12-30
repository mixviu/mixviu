# Remote provider interface

`remote` defines the native I/O boundary for `remoted`. A provider registers a
scheme and supported authentication kinds. The resulting session reports its
effective capabilities, with a separate path-specific check. Each step takes
an absolute deadline and cancellation check. Providers slice network waits
into at most 50 ms and check the step on each wake. Native reply text stays
inside the provider.

List handles pull pages from a single enumeration. The service owns the
cursor, caller binding, expiry and envelope budget. Byte paths and names use
the UTF-8 or padded Base64 union. This implementation bounds decoded byte
strings at 4096 bytes and rejects a trailing slash on a canonical non-root
path. Only `NOT_FOUND` establishes absence.

FTPS opens a control channel with explicit TLS. A matching pin with valid
signature and dates, or a successful unpinned public CA and name check,
permits login. The provider reads the password once from the native source
after that check. A pin challenge closes the probe connection. Acceptance
opens a new connection and verifies the same leaf before login. Certificate review
takes the resolved pin and returns the fresh check after closing the
connection. The service owns the old/new comparison and its wire mapping.
Binary REST fits offset-to-EOF reads. Ordinary FTPS uses plain rename and
reports no atomic no-clobber capability.

SFTP opens a managed OpenSSH subsystem session. Its credential-free enrolment
child waits for the authorised host-key answer. OpenSSH writes known_hosts
and verifies the peer on the separate strict working connection. The binding
carries OpenSSH options and the accepted key's type and fingerprint for display.
A session relying on an existing OpenSSH entry without a remoted enrolment
record reports its resolved endpoint and an absent trust binding.
The session owns the SFTP requests and negotiated limits. READ offsets fit
the same native sink API. The rename capabilities reflect the semantics
verified for that session, including any negotiated replacement extension.

The service can register `remote::sftp::SftpProvider::installed()` from
`mixd`. It uses `/usr/bin/ssh` and its own absolute executable as `SSH_ASKPASS`.
`mixd` handles these invocations before starting the interpreter. Each
enrolment has a private Unix socket and token. Only the expected OpenSSH
child's direct helper can submit the exact endpoint prompt. The service
owns the site and operation binding and selects which continuation receives
acceptance.

SFTP requires OpenSSH 8.7 or newer and trusts the person's OpenSSH config and processes running as the same user.
OpenSSH handles `Match exec`, `Include`, `KnownHostsCommand` and `SendEnv` as it usually does, including for jump hosts.
`SendEnv` can forward only `HOME`, `USER`, `LOGNAME`, `PATH`, `SHELL` and `XDG_RUNTIME_DIR` from the inherited service environment.

Key-file profiles select one `IdentityFile`. Agent profiles use agent keys
and refuse profiles that also load identity files. ProxyJump profiles must
resolve to safe OpenSSH jump settings. An unknown jump peer needs separate
enrolment outside remoted. Through a jump host, a changed or revoked key of
the target is reported as `DISCONNECTED`: the jump server's banner reaches the
same error output, so its text proves nothing about the key. OpenSSH's versioned POSIX rename extension
enables atomic replacement. Plain rename is available without a verified
no-clobber guarantee.

The `sftp-fixture` test feature requires OpenSSH 9.8 or newer and Bubblewrap
with user and PID namespaces. The test binary handles the
same native askpass entry point as `mixd`, with a private account database,
temporary SSH files and a fixture agent. It follows the disposable `sshd`
fixture setup from #1302.

File bytes flow through native sources and sinks. Only typed completion
evidence reaches the service, including the confirmed server size of a
completed temporary upload. Lost rename, delete and mkdir replies produce
an unknown outcome for the service to settle. Queue downloads can use a file sink directly.
The chooser and cache can supply their own native sink after blobd pinning
is available. The fake is available to this crate's tests and to consumers
that enable `test-support` in a dev-dependency. Product dependencies use
the default feature set.
