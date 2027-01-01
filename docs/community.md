# Local review and invited contributions

`community` operates on a downloaded original supplied by the local administrator. It never downloads audio, changes playback, or edits the original. A proposal is evidence for review, not permission to remove audio. Keep private and tokenized feeds local; a hashed episode key does not make their identifiers public.

For the separate browser integration, see [public-only community review](web.md#public-only-community-review). The commands below remain the headless workflow; stop a running `serve` or `web` before commands that open the same proxy data directory. Browser contributions are limited to manually selected supported PCM WAV intervals, even though the CLI also supports encoded-clock MP3 marks.

## Local marks

Derive the v1 key locally from exact public publisher identity strings. Use the publisher's podcast GUID when available; otherwise use its original public feed URL. Preserve the episode GUID exactly. Neither identity input is sent by `identify`.

```sh
soundskip-proxy community identify --kind guid \
  --podcast public-podcast-guid --episode-guid public-episode-guid --public-source
```

Copy `public_key` from that output into `KEY`. For a complete, verified, immutable original in signed 16-bit mono 8 kHz PCM WAV:

```sh
soundskip-proxy community mark --original original.wav --public-key "$KEY" \
  --clock pcm8k-samples --start-ms 2000 --end-ms 3000 --output mark.json
soundskip-proxy community verify --original original.wav --mark mark.json
```

Marking requires unique adjacent anchors and SDK-valid boundaries. WAV marks use the unchanged sample clock, with boundaries on the SDK's 10 ms grid and at least one second of surrounding audio. The local mark stores a SHA-256 digest of the entire original alongside the v1 manifest. Verification refuses a changed file, including changed metadata bytes. Output files are created exclusively, never overwritten, and use mode `0600` on Unix. Use a private working directory on every platform.

For SDK-supported MP3, use `--clock mp3-encoded-frames`. Supply exact frame-clock milliseconds, not rounded decoded-player timestamps. Unsupported MP3 envelopes or unaligned boundaries fail. MP3 marks and lookup results retain the `mp3_encoded_frames` clock; they cannot authorize edits in an FFmpeg decoded clock. This command provides no encoded-to-decoded conversion. Create and review local decoded-clock edits separately through the proxy's editing workflow.

The original is read once into a bounded snapshot before hashing and processing, so the digest and anchors refer to the same bytes. Files must be regular, non-symlink files of at most 128 MiB. Complete originals must be verified by the administrator; successful anchor resolution does not establish download completeness.

## Community candidates

Choose the public key and metadata server explicitly for each lookup:

```sh
soundskip-proxy community lookup --original original.wav --public-key "$KEY" \
  --server https://community.example
```

Lookup uses the SDK's native HTTP transport and a fresh v1 read without credentials or a cached fallback. It resolves the full document against the local snapshot with exact matching only. Missing or empty community data returns `null`. Invalid, ambiguous, or unsupported evidence fails instead of retrying with weaker matching. The result contains the public key, original digest, clock, and local millisecond intervals. The server receives only the public key on this read.

The metadata server is trusted administrator configuration, separate from feed and enclosure fetching. HTTPS is required except for literal loopback HTTP addresses used by local services and synthetic tests. The SDK refuses redirects and implicit proxy credentials. Lookups reveal the requested public episode key to that server; this is not an anonymizing proxy.

## Review and send

Writes are invitation-only. Preparing an operation sends nothing. The submission is limited to the public v1 manifest and a stable random idempotency key:

```sh
soundskip-proxy community submit --original original.wav --mark mark.json \
  --server https://community.example --output pending.json
soundskip-proxy community review --pending pending.json
```

Review shows the exact outbound JSON body and destination, plus a confirmation digest. The pending file additionally stores the local original digest, public key, and clock for validation; those local fields are excluded from the HTTP body. Review output is intended for the trusted local administrator. Keep it and the pending file private.

After inspecting the original, intervals, destination, and outbound body, copy the review's `confirmation` value into `CONFIRMATION`. With the service owner's existing invitation and permission to contribute that public material:

```sh
soundskip-proxy community send --original original.wav --pending pending.json \
  --confirm "$CONFIRMATION" --credential-file invitation-token \
  --public-source --invited --rights-confirmed
```

The token file contains only the token, optionally followed by a newline, without a `Bearer` prefix. Unix token files must be regular, non-symlink files with no group or other permissions (`chmod 600 invitation-token`). On other platforms use `--credential-file -` and supply the token through stdin. Credentials are scoped to the reviewed API base and attached only to the selected write. Do not pass tokens as command-line arguments. The assertions confirm the administrator's existing authorization; they create no new terms or redistribution rights. Private feeds must not be submitted even if the administrator can listen to them.

`send` checks every assertion, the confirmation digest, and the current original digest before reading credentials or dispatching. Submissions also reverify their anchors and clock. Changed bodies, destinations, or originals require a new review. The receipt includes the observation ID and whether a submission was replayed. Acceptance does not establish published coverage or authorize playback edits.

Retain the pending file after any uncertain result and explicitly retry the same file with the same confirmation. Submissions reuse its idempotency key and document. The command never retries automatically or rewrites the pending file. The existing API makes unchanged votes and repeated reports idempotent by contributor and observation; no unsupported idempotency field is added to those bodies.

Votes and reports use an observation ID obtained through the private invitation workflow. They use the same separate review and send steps:

```sh
soundskip-proxy community vote --original original.wav --public-key "$KEY" \
  --server https://community.example --observation OBSERVATION_ID \
  --value negative --output vote.json
soundskip-proxy community review --pending vote.json

soundskip-proxy community report --original original.wav --public-key "$KEY" \
  --server https://community.example --observation OBSERVATION_ID \
  --reason incorrect --output report.json
soundskip-proxy community review --pending report.json
```

The client cannot independently establish an observation's association with a public key. Verify that association in the private invitation workflow before confirming a vote or report. Reports also accept `privacy` and `abuse`; votes accept `positive` and `negative`.

No write includes audio, surrounding samples, local paths, original digests, publisher URLs, feed capabilities, or listening history. Only the v1 anchor hashes and explicitly reviewed public metadata leave the host. This module provides no public intake, evidence listing, or moderation authority.

## Checks

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

Tests use seeded synthetic PCM, structural synthetic MP3 frames, and loopback/fake community transports. They cover exact-clock proposals, digest changes, missing/withdrawn data, rejected redirects, absent confirmation, private identity refusal, scoped credentials, exact outbound bodies, submission replay, votes/reports, and unchanged originals. Structural MP3 tests validate the SDK's encoded-frame contract and make no claim about playable compressed payloads or decoded-clock editing. No live community writes or real recordings are used.
