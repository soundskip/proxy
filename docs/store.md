# Immutable media cache

`store::Store` stores local disposable media without a web-server dependency. Give it a dedicated cache subdirectory, separate from configuration and feed state. It refuses an unrelated nonempty directory, symlink roots, unsafe Unix permissions, malformed records and a second independent opener. `Store::clone` shares the first opener's advisory lock; every `Artifact` lease also holds that lock.

## Publication and leases

IDs are lowercase 64-character hexadecimal strings. The service derives them from an opaque source generation and representation version. Source URLs, credentials and listener-facing capabilities do not belong in filenames or diagnostics.

`put` gives its callback a fresh, nonexistent staging path. The trusted callback must enforce download/render byte limits and deadlines, close the file and return its actual MIME. The store rejects nonregular inputs and unsafe MIME values, copies the input into a separate read-only blob, computes SHA-256 and publishes the blob with checked metadata by a single directory rename. Copying prevents an input hard link or retained input file handle from changing published bytes. Concurrent puts serialize; the first completed representation wins and later puts return it without running their callbacks. Reads continue during staging.

Keep the returned `Artifact` alive until the entire response finishes, including opening and reading its path. Cloning it extends the lease. Callers must treat its path as read-only. Leases prevent eviction but do not extend publication age. New lookups of an expired artifact return `None`; existing holders can finish reading it.

Pruning removes expired unleased objects, then the oldest unleased objects needed to satisfy the byte budget. If pinned objects prevent a new publication, `put` returns `Error::Capacity`; it does not evict other live objects for a publication that cannot fit. `size` reports resident published bytes, including expired pinned objects. It excludes directory/metadata overhead and staging. One callback runs at a time, and staging can transiently contain both its input and the frozen copy: provision up to the published budget plus twice the callback's output bound. The callback API cannot enforce a limit while another component writes its file.

Eviction first persists an empty tombstone. That ID can never publish different bytes, including after restart. At most 16,384 active and retired IDs belong to one cache root; new IDs then fail with `Capacity` to bound metadata growth. Recovering capacity at that limit requires an intentional disposable-cache reset while the service is stopped, with service version/generation rules still preventing old links from being recreated. No reset happens automatically.

Opening the cache removes interrupted staging directories, finishes tombstoned deletions, validates bounded metadata and hashes every unexpired retained blob before serving it. Oversized or expired blobs are removed without hashing their contents. Committed corruption fails closed. Unix publication and deletion sync their parent directories; other platforms use the standard library's rename and file-sync behavior. Advisory locks require a filesystem that implements them; use local private storage, not a shared network volume. Unix modes are 0700 for directories, 0600 for writable private files, and 0400 for frozen blobs. On other platforms, the administrator must supply equivalent private directory ACLs. OS permissions protect against other users, not the account running the proxy or privileged processes.

## HTTP integration

`range::select(total, range, if_range, etag)` returns `Full`, `Partial { start, len }` or `Unsatisfiable`. Supply a strong ETag made by surrounding `Artifact::digest` with double quotes. Do not forward upstream validators for stored bytes.

| Selection | Response |
| --- | --- |
| `Full` | 200, full length and representation |
| `Partial` | 206, `Content-Range: bytes start-end/total`, selected length |
| `Unsatisfiable` | 416, `Content-Range: bytes */total` |

The helper accepts inclusive, open-ended and suffix single-byte ranges. It clamps oversized ends/suffixes, checks empty representations and handles large decimal fields without wrapping. Malformed syntax, unknown units, reversed intervals and multiple ranges are ignored with `Full`. A supplied `If-Range` must exactly match a valid strong quoted ETag; weak tags, dates and mismatches select `Full`.

The service owns GET/HEAD parity, `If-None-Match`, response headers and authorization. It must keep one leased artifact through each response. Missing or expired published versions return an expiry response; they must never trigger a replacement download under the same version. Selecting an original after a processing failure means publishing a different version, not changing bytes behind an existing media URL.

## Tests

Run `cargo test --locked --test store --test range`. Fixtures contain synthetic bytes only. Tests cover concurrent publication, process-lock contention, abrupt process exit during staging and after publication, restart recovery, leases, capacity refusal, expiry, tombstones, corruption, private permissions, range boundaries and validator handling.
