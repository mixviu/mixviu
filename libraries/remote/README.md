# Remote provider interface

`remote` defines the native I/O boundary for `remoted`. A provider registers a
scheme and supported authentication kinds. The resulting session reports its
effective capabilities, with a separate path-specific check. Each step takes
an absolute deadline and cancellation check. Providers use the remaining
budget for blocking I/O and keep native reply text out of typed errors.

List handles pull pages from a single enumeration. The service owns the
cursor, caller binding, expiry and envelope budget. Byte paths and names use
the UTF-8 or padded Base64 union. This implementation bounds decoded byte
strings at 4096 bytes and rejects a trailing slash on a canonical non-root
path. Only `NOT_FOUND` establishes absence.

FTPS opens a control channel with explicit TLS, then uses its own metadata
and data-channel operations. It can suspend connect on a certificate-pin
challenge before login. Certificate review uses a probe-only request,
closes the control channel and returns replacement evidence. Binary REST
fits offset-to-EOF reads. Ordinary FTPS uses plain rename and reports no
atomic no-clobber capability.

SFTP opens a managed OpenSSH subsystem session. Host-key enrolment suspends
connect before authentication, with a continuation for the checked peer.
The session owns the SFTP requests and negotiated limits. READ offsets fit
the same native sink API. The rename capabilities reflect the semantics
verified for that session, including any negotiated replacement extension.

File bytes flow through native sources and sinks. Only typed completion
evidence reaches the service. Queue downloads can use a file sink directly.
The chooser and cache can supply their own native sink after blobd pinning
is available. The fake provider is compiled exclusively in the crate's test
binary.
