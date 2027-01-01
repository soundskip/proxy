# Offline alternate-fill suggestions

`soundskip-proxy alternates --manifest PATH` compares previously approved complete
local break variants with a new complete original. It prints advisory JSON after
scanning the entire original. A match never approves an edit or changes playback.
The command reads no service configuration or credentials and makes no network
requests.

```sh
soundskip-proxy alternates --manifest /private/alternates.json
soundskip-proxy alternates --manifest - < /private/alternates.json
```

Keep the manifest private. It contains local listening history and paths. Use
trusted files that the local operator obtained independently; do not accept
manifests from feeds, community responses, or untrusted users.

## Temporary storage

Set `TMPDIR` on Unix to an existing private, writable directory on a disk-backed
filesystem before running the CLI. Other platforms use their native temporary
directory selection. The command creates a private subdirectory and bounded
anonymous snapshot files there; it never falls back to another location after a
scratch failure. The library's `suggest_in(json, scratch)` accepts an explicit
scratch directory. `suggest(json)` uses the platform temporary directory.

The default Compose `/tmp` is a 64 MiB memory filesystem, smaller than the 256 MiB
per-input limit. For container alternate commands, select scratch on the existing
private disk volume. After following [Docker setup](deploy.md#docker-setup), run:

```sh
sudo install -d -m 0700 -o 65532 -g 65532 \
  "${SOUNDSKIP_PRIVATE_DIR:?Set the existing absolute private directory}/alternate-scratch"
docker compose run --rm --no-deps -e TMPDIR=/private/alternate-scratch \
  proxy alternates --manifest /private/alternates.json
```

Use the same private mount and mapped ownership as the deployment. Place the
manifest and recordings there with access restricted to the container user; their
manifest paths must use container paths such as `/private/original.wav`. Setting
host `TMPDIR` alone does not pass it into the container. Keep the bounded `/tmp`
mount and the read-only root filesystem unchanged. Reserve at least 256 MiB free
for the one live snapshot, plus space for the operator's inputs and other private
state. Full or unwritable scratch produces a sanitized error and no suggestion.

## Manifest

Use absolute local paths to complete WAV or MP3 files with lowercase `.wav` or
`.mp3` extensions. The actual format must match the extension: PCM or float WAV,
or raw MPEG Layer III frames with optional ID3v2 headers and an ID3v1 trailer.
Free-format MP3 and other metadata trailers are unsupported. Renaming an MP4/M4A,
AAC, MPEG Layer II, or other input does not make it acceptable. Supply the SHA-256
of each complete file's bytes, including the original. The command copies each
file into a private temporary snapshot, checks its digest, and decodes that
snapshot. File replacements cannot change the bytes
being matched after verification. Temporary snapshots are discarded on completion
or error.

The following is a schema example. Replace the digest placeholders with actual
64-character lowercase hexadecimal SHA-256 values before running it.

```json
{
  "schema_version": 1,
  "clock": "decoded-mono-pcm-8000hz",
  "complete_recordings": true,
  "break_id": "break-a",
  "original": {
    "path": "/private/new-original.mp3",
    "sha256": "REPLACE_WITH_ORIGINAL_SHA256"
  },
  "references": [
    {
      "variant_id": "fill-a",
      "audio": {
        "path": "/private/approved-original-a.wav",
        "sha256": "REPLACE_WITH_REFERENCE_A_SHA256"
      },
      "start_sample": 32000,
      "end_sample": 64000,
      "manually_approved": true
    },
    {
      "variant_id": "fill-b",
      "audio": {
        "path": "/private/approved-original-b.mp3",
        "sha256": "REPLACE_WITH_REFERENCE_B_SHA256"
      },
      "start_sample": 32000,
      "end_sample": 56000,
      "manually_approved": true
    }
  ]
}
```

Each reference must contain the complete recording, including context before and
after the marks. Its half-open `[start_sample, end_sample)` marks must have been
manually approved as the complete fill of the same logical break. Include every
adjacent ad in that fill. Different alternatives can have different durations.
`complete_recordings` is the operator's assertion about these files, not a claim
that the command can recognize an episode or recover missing content. The caller
must associate the references with the correct episode.

The source ID is the SHA-256 of the complete reference file. Reimporting identical
bytes with identical marks, including under another variant name, contributes one
reference; the first variant name wins. Conflicting marks on the same source are
an error. A variant ID cannot refer to different source bytes or marks. IDs use
1..64 ASCII letters, digits, underscores, or hyphens. These IDs establish local
provenance only; they do not authenticate independent people.

Unknown JSON fields are errors, including votes, labels, and credentials. A local
approval supplies a reference, never a community vote. The SDK receives an empty
community-label collection.

## Clocks and decoding

All input marks and output intervals use the SDK's decoded mono signed-i16 8 kHz
clock, starting at the first decoder output sample. Divide sample coordinates by
8000 for seconds. The command uses `soundskip::media` for both references and the
original, then streams those samples through the SDK acoustic fingerprinter and
`variants` scanner. It retains neither complete decoded PCM nor the original
recording in memory.

MP3 encoder priming, padding, and container edits are not corrected by this
profile. Raw MPEG frame positions, community v1 MP3 times, gapless player times,
and an FFmpeg preview clock are not interchangeable with these sample marks.
Approve reference marks against a preview exported using this SDK decoding
profile; do not copy marks from another clock without independently verifying
their alignment. Merely converting an existing mark from milliseconds does not
establish that alignment.

A successful decode must reach a declared duration. MP3 files without a usable
duration header are rejected because their EOF cannot be verified by the decoder.
A digest proves which local file was used, not that it is a complete episode.
Truncation, decoding errors, unsupported input, and resource-limit failures
produce an error with no suggestion. The command does not retry with a weaker
profile or invoke another decoder.

## Results

The output contains the original digest, logical break ID, complete decoded sample
count, and explicit clock. It includes no file paths. `advisory_only` is always
`true`, and `community_evidence_used` is always `false`.

- `review_only` includes a candidate's sample boundaries, matching variant IDs,
  and nominal fingerprint-grid uncertainty. Its `local_only` reason identifies a
  local acoustic suggestion without community labels.
- `withhold` includes no candidate. Unknown fills, repeated audio, conflicting
  accepted intervals, and insufficient complete inside evidence remain withheld.
  Error-free withholding is a successful command result, not a decoding failure.

`references` lists each deduplicated source ID and retained variant ID.
`known_variant_matched` reports participation in the final review candidate;
withheld decisions set it to false. `duplicate_references_ignored` reports ignored
reimports and does not increase confidence. No output type represents an approval,
cut, contribution, or permission to skip. Any later edit requires fresh human
review on the actual rendering clock and the normal digest-bound approval flow.

The SDK applies its unchanged acoustic policy: complete known-inside evidence,
whole-recording uniqueness, similarity 0.94, and margin 0.06. Acoustic similarity
is approximate. Small or spectrally similar editorial changes can survive these
checks. Grid uncertainty is not a guaranteed bound on alignment error.

## Limits and verification

The command accepts one logical break with 1..32 input references and a manifest
of at most 65,536 bytes. Each file is limited to 256 MiB, aggregate copied bytes to
1 GiB, and each decoded recording to 24 hours. Duplicate imports count toward the
input and byte budgets. The SDK additionally bounds mark length and required
context. Symlink inputs and non-regular files are rejected. Standard input is
available only for the manifest, never for audio. Errors omit paths and decoder
details.

`tests/alternates.rs` uses seeded synthetic noise in real WAV containers,
FFmpeg-generated MP3s, and unsupported-format controls. It checks disk-backed
snapshots larger than 64 MiB, scratch cleanup and failure, format disguises,
different-duration known alternatives, digest changes, duplicate source aliases,
unknown replacements, local editorial changes,
whole-recording repetition, unknown residual insertion, removed fills, truncation,
strict schema validation, and CLI argument parsing. FFmpeg with `libmp3lame` is a
test requirement, not a runtime dependency of this command.

The focused known-alternative check covers 56,000/56,000 marked samples with zero
editorial-loss samples. All five negative controls withhold with zero wrong
candidates. These deterministic cases are not a corpus accuracy estimate, a broad
replacement-recall result, or evidence for automatic skipping.
