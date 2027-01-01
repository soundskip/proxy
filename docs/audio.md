# Local audio editing

`audio::preview` creates a new WAV for local review. `audio::render` removes only caller-approved cuts and creates a new WAV or lossy MP3. Neither function grants approval, performs matching, fetches media, or publishes audio. The service must retain the original when processing fails.

## Approval clocks

The caller verifies the SHA-256 binding against the immutable downloaded original under its approval lock. Cuts require explicit local approval on the corresponding original preview:

| Input | MIME | Approval clock | Preview | Render |
| --- | --- | --- | --- | --- |
| Signed 16-bit mono 8 kHz PCM WAV | `audio/wav`, `audio/x-wav`, `audio/wave` | `decoded-pcm-v1` | Byte-for-byte WAV copy | WAV with retained samples unchanged |
| Validated Layer III MP3, fixed sample rate and channel count | `audio/mpeg` | `ffmpeg-decoded-v1` | Local FFmpeg PCM16 WAV decode at native rate/channels | PCM cut followed by local FFmpeg/libmp3lame reencoding |

MP3 preview and render share the same decoder, arguments, and sample clock. Preview never reencodes MP3. Exact encoded v1 MP3 markers use a different clock and cannot supply these cuts. Do not convert their times by assumption. Changing the installed decoder requires renewed local preview/approval; the clock name does not promise identical gapless behavior across FFmpeg versions.

MP3 supports mono/stereo and decoded rates from 8 through 48 kHz. Content validation rejects incomplete frame envelopes, changing rate/channel profiles, invalid frame headers, and inconsistent Xing/Info frame counts. ID3v2 prefixes and ID3v1 trailers are accepted; free-format streams, arbitrary trailing tags, and other unsupported envelopes are refused. Envelope validation plus strict decoding cannot establish the publisher's intended completeness; the caller must supply a verified complete download.

Cuts are sorted, non-overlapping, nonempty half-open millisecond intervals. Adjacent cuts are allowed. Each boundary rounds up to the next decoded sample frame: `ceil(ms * sample_rate / 1000)`. Every channel in that frame is removed. The end must lie within the decoded duration, and some audio must remain. Invalid plans fail as a whole. No frame-clock fallback, approximate retry, raw MP3 frame splicing, or stream copy occurs.

MP3 output is lossy 192 kbit/s requested encoding; libmp3lame may choose a lower bitrate for low sample rates. Native rate and channels must survive verification. Pipe encoding omits a seek/gapless header, so output playback can include encoder delay and trailing padding; validation permits at most 3,456 additional decoded frames. This does not imply MP3 retained samples are bit-identical or that its edited duration is exact. Preview the rendered file before approval. Embedded metadata is not retained. WAV rendering also drops ancillary chunks; WAV preview preserves them. Publisher chapter/transcript timestamps remain on the original timeline unless the caller handles them separately.

## Bounds and failures

The host must explicitly enable MP3 reencoding before calling `render` for MP3. A trusted local `ffmpeg` executable with the MP3 decoder and `libmp3lame` encoder must be on `PATH`; WAV editing does not require it. FFmpeg 9.0.2 exercises the synthetic tests. This is a managed local child, not an OS sandbox: run the service with a patched FFmpeg, an unprivileged account, and host/container memory and CPU limits.

FFmpeg receives a fixed argument vector, forced local demuxer, `file,pipe` protocol whitelist, disabled stdin, discarded diagnostics, stripped metadata, one codec/filter thread, strict decode/CRC error handling, and a 64 MiB per-allocation ceiling. Forced MP3/WAV demuxers do not interpret remote playlists. No shell or user-supplied FFmpeg options are used. Each child has a 120-second wall-clock deadline and is killed and reaped on cancellation or timeout. A bounded stdout copy accepts at most its byte budget plus one sentinel byte before cancellation. Error text contains no paths or backend output.

Encoded MP3 input is limited to 256 MiB; WAV input and each decoded PCM stage are limited to 2 GiB. ID3v2 payloads are limited to 16 MiB and plans to 4,096 cuts. Final output is bounded by `min(max_bytes, 2 GiB)`. MP3 decoding uses its own 2 GiB ceiling during render, independently of the smaller encoded-output budget. Explicit local previews can use a 2 GiB budget; do not reuse a small compressed-download budget as the decoded export budget. Processing streams samples without loading entire audio files into memory. Temporary disk usage can include the original snapshot, decoded PCM, edited PCM, encoded output, and verification PCM simultaneously; allocate host storage accordingly.

Input must be a regular local file, not a symlink. The caller must prevent concurrent mutation or replacement of its immutable source. Private temporary files live beside the destination and are removed on ordinary errors. The destination must be NEW; atomic no-clobber publication never overwrites an existing file or symlink. The original remains untouched. Files left by a process or host crash may require cache recovery. Unsupported content, missing FFmpeg, resource limits, and invalid cuts return errors without publishing a destination.

## Synthetic checks

Run with FFmpeg available:

```sh
CARGO_NET_GIT_FETCH_WITH_CLI=true cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

Tests use generated calibration tones, not podcast recordings. WAV tests remove 8,000 approved frames and compare all 24,000 retained editorial frames exactly: zero editorial sample loss. Stereo 44.1 kHz MP3 tests remove the complete middle-second marker, retain both surrounding test signals, check the removed frequency is absent from retained interiors, and verify duration within the documented padding bound. Mono 8 kHz MP3 exercises the low-rate path. These checks demonstrate actual removal; they do not measure general matching/classification coverage, perceptual seam quality, or lossless MP3 fidelity. Other checks cover truncation, MIME mismatch, malformed plans, output budgets, source/destination protection, cleanup, redacted errors, sample rounding, and child timeout/reaping.
