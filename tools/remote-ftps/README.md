# Explicit FTPS fixture

`mix tools/ci.mix remote-fixtures` runs the OpenSSH enrolment proof first.
It then builds the FTPS fixture and checks its wire behaviour over loopback.
Mix prepares the job directory and starts and stops the process. Rust supplies
the control socket's in-place TLS upgrade after `AUTH TLS` and runs the data
transfer concurrently with the control connection so `ABOR` can interrupt it.
Mix owns the daemon process groups. The Linux supervisor adopts and reaps
descendants that leave those groups, including established OpenSSH sessions.

The fixture binary takes a workspace directory and a ready-file path, followed
by any fault switches. It publishes the ephemeral control port by renaming the
ready file into place.
The workspace must contain a `data/` directory and `certs/valid.der` and
`certs/valid.key` in DER and PKCS#8 respectively. The test login is
`fixture` with password `fixture-password`.

The fixture serves the same file bytes for `TYPE A` and `TYPE I`. It accepts
`STRU F`, `MODE S` and `OPTS UTF8 ON`. Once the client sends `EPSV ALL`,
the connection accepts only EPSV for opening data sockets.

| Switch | Behaviour |
| --- | --- |
| `--no-mlsd` | Omits MLST from FEAT and refuses MLSD and MLST |
| `--clear-data` | Sends clear data after accepting PROT P |
| `--changed-certificate` | Uses the `certs/changed` certificate and key |
| `--wrong-host-name` | Uses the `certs/wrong` certificate and key |
| `--cut-after=N` | Drops the data connection after N bytes |
| `--stall-data` | Pauses the transfer after its first byte |

The optional real-daemon reconnect check uses ProFTPD with `mod_tls`. On
Ubuntu 24.04 the packages are `proftpd-core` and `proftpd-mod-crypto`. Run
the check with a foreground instance, private config and high loopback port.
The CI stage reports a skip if the binary or TLS module is missing.

The provider interop test uses `REMOTE_FTPS_PROFTPD` for the absolute path to
ProFTPD and runs with a private foreground server and default TLS session reuse.
Run `cargo test -p remote-ftps-fixture --test proftpd -- --nocapture` to see
the result or the skip when the variable is unset.

Up to eight system hostname lookups can outlive their callers because the OS resolver cannot be interrupted.

The provider offers TLS 1.2 first for reusable data sessions. A control handshake
that receives a protocol-version alert can retry once with TLS 1.3. With a
TLS 1.3-only server that requires resumption and issues tickets only on the
control connection, exhausting those tickets fails the transfer with
`ProtectionRequired`. Data transfers never reconnect automatically.
