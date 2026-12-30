# secret

The optional system unit `secret@.service` runs `mixd run secret --require-broker-unit` as the desk user. The installer renders `User=mix` for that account. The session environment file is required so the service uses the session's store and key paths. The unit stays disabled pending security review. One process owns the login collection. It requires the verified Unix Bus and a registered local caller under the same uid.

## What is protected

With `--require-broker-unit`, `secret` must find its own instanced system
unit in its cgroup v2 path. It logs the reason and exits if that membership
is unavailable, including when only a legacy hierarchy shows the unit. It
accepts only a Unix listener in the exact system cgroup for
`noded@<same instance>.service`. Before each handshake, including on reconnect,
it checks the original listener's cgroup and then its liveness via
`SO_PEERPIDFD`. On failure it stays offline and retries. It cannot register
or serve requests over that connection. TCP discovery and fallback are
disabled in this mode. Kernels without `SO_PEERPIDFD` cannot establish
this connection or validate the bound name on noded's side.

Without the argument, `secret` logs that it skips the broker system-unit
check and reports `broker_unit_binding: false`, even inside a system unit.

The first create needs no prompt. It reuses a valid `<Etc>/secret-key/login.key` or creates a random 32-byte key there before creating `<Var>/secret/login.mx`. An unusable key stays in place. Etc and Var come from MixViu path configuration. Use separate private directories (0700) and files (0600). The service never changes existing modes. A key-file store opens before registration. An explicit lock erases the open keys and plaintext. A subsequent unlock uses the key file immediately.

On fresh and upgraded desks, the unit runs tmpfiles before startup to create a missing `<Etc>/secret-key` as `mix:mix` with mode `0700`, and the store reports any resulting fault itself.

**Without a passphrase anyone who can read the user's files, or a backup containing both files, can read the secrets. A backup of a key-file store without the matching key file cannot be opened.** Restore the matching key and call `secret.unlock` if the state is `key_missing`. Never replace the key to repair a missing one.

An unlocked store can enable, change or disable passphrase protection through the Rust library. Each change replaces the master key, salt and nonces and encrypts the collection again. A passphrase change does not protect copies made before it. There is no recovery key. Losing the passphrase loses access to that copy. The protected prompt is pending. There is no passphrase input through the Bus or Mix.

The clear table contains opaque random item IDs and attributes, including account names. They are readable on disk and in backups. Locked answers are unverified until unlock authenticates the exact table and header. Labels, values, content types and times are encrypted. The service refuses a damaged store and does not repair or overwrite it. A whole-file rollback by someone with write access is possible.

Local apps running as the user generally have read and write access to an unlocked collection. The broker sets the sender. Callers whose names start with `mcp-` receive `forbidden` for item get, create, set and delete, including through `execute`. They can search, get item info with an empty label, lock, unlock and query history. **An agent with a shell under the same uid can still read or change an unlocked store.** Real isolation requires a separate security boundary. Callers are responsible for protecting returned bytes and transport buffers.

## Bus contract

All commands below have the `secret.` prefix. Bodies and replies are JSON. IDs are 32 lowercase hexadecimal characters. Attributes are string maps. Secret bytes use padded standard Base64, including for text. Errors use a fixed `error` code and a `hint`. No reply is held open for user input.

| Command | Input and result |
|---|---|
| `props.get` | Returns state, protection (`key-file` or `passphrase`), history (`ok` or `degraded`), item_count, generation, old_keys (a count or null), key_move and broker_unit_binding. |
| `search` | Supply attributes. Subset equality gives locked and unlocked ID arrays. |
| `item.info` | Supply id for attributes, locked, label, created and modified. Locked labels are empty and times zero. Callers starting with `mcp-` always receive an empty label. Times are Unix seconds. |
| `item.get` | Supply ids for an items array of id, secret and content_type. Repeated IDs count once. |
| `item.create` | Supply label, attributes, secret and content_type. Optional replace matches the full attribute set. Returns id. |
| `item.set` | Supply id and any of label, attributes, secret and content_type. |
| `item.delete` | Supply ids. The batch is atomic and repeated IDs count once. |
| `unlock` | Optional ids. Returns all unlocked IDs or a prompt ID. |
| `prompt.show`, `prompt.cancel` | Supply prompt. Show returns prompt_unavailable. Cancel, lock, collection reload, disconnect, shutdown and the 120-second deadline dismiss outstanding prompts. |
| `lock` | Drops plaintext and keys. |
| `history` | Optional UTC since and until strings and integer limit from 0 to 1000 (default 100). Invalid limits return `invalid`. An unreadable history returns empty rows with `history` set to `degraded`. |
| `actions`, `execute` | List actions or send id and params for lock, unlock, search, delete or history. |

Only `prefs` may call `secret.reset`. It moves the collection and any key aside as `login.mx.lost-<timestamp>` and `login.key.lost-<timestamp>` in their respective directories. After an interrupted reset, first use reuses a valid key left at `login.key`.

Only a verified local caller registered as `portald-secrets` can supply top-level `on_behalf_of`, including after a restart. Delegation from `portald` is refused. The numeric D-Bus unique name in `sender` is audit information and grants no authority. Free-form app hints are ignored. Prompts belong to the connection and delegated sender that requested them. Each such caller can have eight open, with a service limit of 128. Disconnect dismissals are published after reconnection.

Follow `secret.props.changed` for state snapshots, `secret.changed` for kind and IDs, and `secret.prompt.done` for prompt, dismissed and unlocked. Only this service can publish those topics. A full publisher queue drops events and retains the newest pending props. Refresh with `props.get` after a gap.

History under `<Var>/secret/history` retains operator metadata for up to 30 days in 1 MiB segments within 8 MiB. The principal includes the broker's registered caller name in `from`, limited to 128 UTF-8 bytes. History records gaps at startup, after pruning and when writing resumes after an outage. During a write failure, history is `degraded`. Reads and committed changes keep their normal results.

### States and errors

Read `state` first. When the service cannot parse a collection, the default protection and zero counts for items and generation do not establish that the store is empty. Call `secret.unlock` after restoring a backup or fixing a recoverable fault. It checks the files on disk in every non-fatal state, then uses the key file or returns a prompt if the passphrase collection is locked. An open collection with unchanged files stays open. An absent store unlocks successfully with an empty list.

The next write or `secret.unlock` detects a replacement for a loaded collection. Until then, reads serve the in-memory collection. When the service believes the collection is absent, other verbs check the filename without reading the file. They report `changed` if it has appeared and `io` if the check fails. `props.get` returns the detected state as a snapshot. After a restore the generation can stay the same or decrease. Every reload emits `secret.props.changed`, including when the reload fails or leaves the generation unchanged.

| State | Meaning |
|---|---|
| `absent` | No collection file exists. The first create can initialise it. |
| `locked` | The collection is loaded with no decrypted items in memory. |
| `unlocked` | The collection has been authenticated and its items are available. |
| `key_missing` | The key is missing, a symlink, the wrong length or cannot open this collection. Restore the matching key. |
| `unsafe_permissions` | The collection, key or key directory failed a privacy check. At the collection path only a regular file is allowed. Check ownership and modes. |
| `io` | The service could not check the collection path or read the collection or key. Check storage access. |
| `changed` | A collection appeared at a previously absent path, or a write detected a different collection or key. The item count is zero until reload. Check both files before unlocking. |
| `damaged` | The file failed parsing or body authentication. Retrying unlock with the same damaged file keeps this state. Restore a verified backup. |
| `crypto` | A cryptographic operation failed while opening the store. |
| `directory_sync` | A rename could not be confirmed durable. The service stops. |
| `reset_incomplete` | Only the first reset move succeeded. The service stops. |

| Error code | Meaning |
|---|---|
| `invalid` | An argument, type, size or protection choice is invalid. History bounds must be strings and the limit must be an integer from 0 to 1000. |
| `forbidden` | The caller, delegation or requested action is disallowed. |
| `not_found` | The requested item, prompt or collection for reset does not exist. |
| `locked` | This operation needs an open store. |
| `prompt_unavailable` | Interactive unlock is pending implementation. Cancel the prompt or allow it to expire. |
| `busy` | A lock or destination is taken or a prompt limit was reached. |
| `unsafe_permissions` | A privacy check failed. Use the current user's private regular files (0600, one link) and directories (0700). |
| `key_missing` | No usable matching key file was available. |
| `changed` | A collection appeared or a write detected an on-disk change. Call `secret.unlock` to read the files again. |
| `wrong_passphrase` | The supplied passphrase could not open the master key in the library API. |
| `tampered` | The stored format or authenticated contents failed verification. The state is `damaged`. |
| `io` | A storage operation failed. |
| `crypto` | Random generation, key derivation or encryption failed. |
| `directory_sync` | A directory sync failed after a rename. Check both files after restart before retrying. |
| `reset_incomplete` | The second reset move failed. Check the live and archived files after restart. |

## Storage

### Archived keys

`old_keys` counts visible regular files named `login.key.lost-*` in the key directory. It excludes symbolic links. The count is zero for a missing directory and null if the directory cannot be listed safely. `key_move` is `refused` if the last attempt to move an obsolete key aside failed and the key remains in place. It starts at `ok` and returns to `ok` after successful cleanup or reset. The service retries cleanup at the next successful passphrase unlock.

**The service never deletes a key.** When you turn on a passphrase, the old key stays on disk under `<Etc>/secret-key/login.key.lost-*`. It can open only copies made before that change. It cannot open the current store.

To recover an archived key-file store, try the key with the same timestamp first, then the other saved keys. The timestamp is only a hint. A passphrase archive needs the passphrase in use when that copy was made.

To close access to old copies, delete the `login.key.lost-*` files and old backups containing those keys. Check what you still need first. Deleting the last copy of a key permanently closes access to every archive that depends on it.

### Writes

Disk operations run on the service loop to keep writes ordered. **A hung disk stops the service.** Unsafe permissions on the collection directory itself or on its lock file prevent startup because the service needs a safe lock before it can register. A failed directory sync after any rename or an incomplete reset locks the store and stops the process. Check the files on restart. If moving the old key fails after a protection change, the new protection stays in effect and the next passphrase unlock retries the move. Turning the passphrase off requires the move to succeed before installing the fresh key.

Version 1 uses little-endian lengths, sorted unique IDs and attribute keys, and one encrypted body in table order. The maximum table and sealed body sizes are 1 MiB and 16 MiB. Limits are 4096 items, 64 attributes per item and 1024 UTF-8 bytes per key or value. The per-user key file or PBKDF2-HMAC-SHA256 (600,000 iterations) wraps a random master with AES-256-GCM. HKDF-SHA256 derives the body key. The body uses AES-256-GCM with the exact prefix through the clear table as associated data. An advisory lock excludes another writer. Replacements sync the temporary file and rename within the directory, then sync the directory. Enabling a passphrase commits the collection before moving the key aside. Disabling it commits the new key first.
