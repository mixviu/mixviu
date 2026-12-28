# secret

The optional user unit `secret@.service` runs `mixd run secret`. It is disabled pending security review. One process owns the login collection. It requires the verified Unix Bus and a registered local caller under the same uid.

## What is protected

The first create needs no prompt. It writes a random 32-byte key to `<Etc>/secret-key/login.key` before creating `<Var>/secret/login.mx`. Etc and Var come from MixViu path configuration. Use separate private directories (0700) and files (0600). A key-file store opens before registration. An explicit lock erases the open keys and plaintext. A subsequent unlock uses the key file immediately.

**Without a passphrase anyone who can read the user's files, or a backup containing both files, can read the secrets. A backup of a key-file store without the matching key file cannot be opened.** Restore the matching key and call `secret.unlock` if the state is `key_missing`. Never replace the key to repair a missing one.

An unlocked store can enable, change or disable passphrase protection through the Rust library. Each change replaces the master key, salt and nonces and encrypts the collection again. A passphrase change does not protect copies made before it. There is no recovery key. Losing the passphrase loses access to that copy. The protected prompt is pending. There is no passphrase input through the Bus or Mix.

The clear table contains opaque random item IDs and attributes, including account names. They are readable on disk and in backups. Locked answers are unverified until unlock authenticates the exact table and header. Labels, values, content types and times are encrypted. The service refuses a damaged store and does not repair or overwrite it. A whole-file rollback by someone with write access is possible.

Any local app running as the user can read or change an unlocked collection. The broker sets the sender. Names starting with `mcp-` cannot call `secret.item.get`, and actions never return values. **An agent with a shell under the same uid can still read an unlocked store.** Real isolation requires a separate security boundary. Callers are responsible for protecting returned bytes and transport buffers.

## Bus contract

All commands below have the `secret.` prefix. Bodies and replies are JSON. IDs are 32 lowercase hexadecimal characters. Attributes are string maps. Secret bytes use padded standard Base64, including for text. Errors use a fixed `error` code and a `hint`. No reply is held open for user input.

| Command | Input and result |
|---|---|
| `props.get` | Returns state, protection (`key-file` or `passphrase`), item_count and generation. |
| `search` | Supply attributes. Subset equality gives locked and unlocked ID arrays. |
| `item.info` | Supply id for attributes, locked, label, created and modified. Locked labels are empty and times zero. Times are Unix seconds. |
| `item.get` | Supply ids for an items array of id, secret and content_type. |
| `item.create` | Supply label, attributes, secret and content_type. Optional replace matches the full attribute set. Returns id. |
| `item.set` | Supply id and any of label, attributes and secret. |
| `item.delete` | Supply ids. The batch is atomic. |
| `unlock` | Optional ids. Returns all unlocked IDs or a prompt ID. |
| `prompt.show`, `prompt.cancel` | Supply prompt. Show returns prompt_unavailable. Cancel, lock, shutdown and the 120-second deadline dismiss outstanding prompts. |
| `lock` | Drops plaintext and keys. |
| `history` | Optional UTC since and until strings and limit (default 100, maximum 1000). Returns rows. |
| `actions`, `execute` | List actions or send id and params for lock, unlock, search, delete or history. |

Only `prefs` may call `secret.reset`. It moves the old file to `login.mx.lost-<timestamp>`. Only `portald` can supply `on_behalf_of`, bound to the epoch and connection from its first call. Use a numeric D-Bus unique name in sender. The service records that name, ignoring free-form app hints. Restart the service to bind a replacement portal.

Follow `secret.props.changed` for state snapshots, `secret.changed` for kind and IDs, and `secret.prompt.done` for prompt, dismissed and unlocked. Only this service can publish those topics. History under `<Var>/secret/history` retains operator metadata for up to 30 days in 1 MiB segments within 8 MiB, with startup and pruning gaps.

## Storage

Version 1 uses little-endian lengths, sorted unique IDs and attribute keys, and one encrypted body in table order. The maximum table and sealed body sizes are 1 MiB and 16 MiB. Limits are 4096 items, 64 attributes per item and 1024 UTF-8 bytes per key or value. The per-user key file or PBKDF2-HMAC-SHA256 (600,000 iterations) wraps a random master with AES-256-GCM. HKDF-SHA256 derives the body key. The body uses AES-256-GCM with the exact prefix through the clear table as associated data. An advisory lock excludes another writer. Replacements sync the temporary file and rename within the directory, then sync the directory. Enabling a passphrase commits the collection before removing the key. Disabling it commits the new key first.
