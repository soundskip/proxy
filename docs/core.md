# Headless service

`soundskip-proxy` gives a self-hosting listener private RSS and immutable audio URLs. It downloads registered feeds and audio to that listener's host. Original audio is the default. Community matches are review material, never permission to cut audio. `serve` exposes no UI or HTTP administration. The separate opt-in native [`web` command](web.md) runs RSS plus loopback-only browser administration.

## Start

Build with a stable Rust toolchain:

```sh
cargo install --locked --path .
mkdir -m 700 "$HOME/soundskip-private"
soundskip-proxy init --config "$HOME/soundskip-private/config.json"
```

Put a source in `$HOME/soundskip-private/source.json` with mode `600`:

```json
{"url":"https://publisher.example/feed.xml","authorization":null,"public":false}
```

Replace the example URL with a feed you are entitled to process. `authorization` optionally contains a complete HTTP authorization value. Keep credentials out of command arguments and URLs. Private feeds are the default; `public:true` permits explicit community lookups using public SDK episode identity. It does not submit evidence or approve edits.

```sh
soundskip-proxy feed add --config "$HOME/soundskip-private/config.json" \
  --source-file "$HOME/soundskip-private/source.json"
soundskip-proxy refresh --config "$HOME/soundskip-private/config.json"
soundskip-proxy serve --config "$HOME/soundskip-private/config.json"
```

`feed add` prints a local feed ID and subscription URL. Copy that URL into your podcast app. Treat it as a password: anyone holding it can read that subscription and its media. Publisher metadata can contain private links; the proxy is not an anonymizer. The feed preserves publisher metadata, including duration, chapters and transcripts on the **original** timeline after cuts.

Feed retrieval and media downloads allow public network destinations only. Private-network feeds and embedded URL credentials are rejected. Authentication is scoped to the registered source origin; other enclosure origins and cross-origin redirects do not inherit it. Pending downloads use the current subscription's authorization after restart, including credential rotation or removal. Media versions never store authorization headers. Opening older state discards and removes saved header copies. Downloads and the disposable cache have independent size limits.

## Administration

Stop `serve` or `web` before running CLI commands against its data directory. A single-process cache lock prevents competing instances. Restart to apply manual configuration changes. CLI administration uses the current OS user's access to private configuration and state. In-page administration uses the running `web` process; it has a separate loopback listener and an ephemeral startup token, never a remote admin endpoint.

```sh
soundskip-proxy feed list --config CONFIG
soundskip-proxy status --config CONFIG
soundskip-proxy status --config CONFIG --feed FEED_ID
soundskip-proxy preview-original --config CONFIG --feed FEED_ID --episode EPISODE_ID --output decoded-preview.wav
soundskip-proxy export-original --config CONFIG --feed FEED_ID --episode EPISODE_ID --output encoded-original.mp3
soundskip-proxy preview-edit --config CONFIG --feed FEED_ID --episode EPISODE_ID --approval-file approval.json --output edited-preview.wav
soundskip-proxy candidates --config CONFIG --feed FEED_ID --episode EPISODE_ID
soundskip-proxy approve --config CONFIG --feed FEED_ID --episode EPISODE_ID --approval-file approval.json
soundskip-proxy restore --config CONFIG --feed FEED_ID --episode EPISODE_ID
soundskip-proxy feed rotate --config CONFIG --feed FEED_ID
soundskip-proxy feed remove --config CONFIG --feed FEED_ID
soundskip-proxy prune --config CONFIG
soundskip-proxy community --help
```

`feed list`, `feed add` and `feed rotate` deliberately print capability secrets to the trusted terminal. Other status output contains counts, opaque local IDs and original-byte digests, not source URLs or credentials. Rotation revokes the prior capability for feed and media routes. Removal revokes the subscription. Cached bytes remain until retention removes them.

`preview-original` (also available as `preview`) writes a new decoded WAV and prints the **original-byte** SHA-256 digest and approval clock. Supported mono 8 kHz signed 16-bit PCM WAV keeps its decoded sample timeline, `decoded-pcm-v1`. MP3 uses local FFmpeg through exactly the same decode pipeline as the renderer, clock `ffmpeg-decoded-v1`; preview output is bounded to 2 GiB. Measure intervals on that WAV, not an arbitrary player's seek clock or encoded MP3 frame markers. `export-original` separately copies exact encoded bytes for community marking. Both commands refuse existing output files. Create a mode-600 approval JSON file:

```json
{
  "digest": "REPLACE_WITH_64_HEX_ORIGINAL_DIGEST",
  "clock": "decoded-pcm-v1",
  "cuts": [{"start_ms": 1000, "end_ms": 2000}]
}
```

Run `preview-edit` with that file, then listen to the edited joins before running `approve` with the same approval file. Preview renders audio without changing any feed selection or URL. Approval applies only to those original bytes and explicit intervals. Invalid digest, clock, cuts, unsupported media, or failed processing leaves playback selection intact. MP3 editing additionally requires `allow_mp3_reencode:true`, FFmpeg, and clock `ffmpeg-decoded-v1`; it is lossy reencoding, not frame splicing. PCM WAV editing preserves retained samples exactly. Successful approval publishes a new URL. `restore` publishes another URL for the intact original; previously issued edited URLs keep their original bytes until expiration. Community candidates retain their own evidence clocks and must not be copied into decoded-clock approvals without local verification. Explicit community operations live under `community`; the RSS service performs no automatic contributions.

## Configuration

`init` writes versioned JSON with these defaults:

```json
{
  "version": 1,
  "listen": "127.0.0.1:8787",
  "public_base": "http://127.0.0.1:8787",
  "data_dir": "/absolute/private/config-parent/data",
  "max_cache_bytes": 1073741824,
  "max_age_secs": 604800,
  "max_feed_bytes": 2097152,
  "max_media_bytes": 268435456,
  "refresh_secs": 1800,
  "allow_mp3_reencode": false,
  "community_server": null,
  "feeds": []
}
```

Use private regular configuration/source/approval files and a dedicated private data directory. On Unix, files must have mode 600 and directories must have no group/other access. Do not share the cache directory with unrelated files. The service keeps upstream credentials in private configuration and feed snapshots in private local state.

`public_base` sets generated URLs and the exact accepted HTTP Host authority. Its URL must have no credentials, query, fragment or non-root path. Bind is an explicit numeric socket address. Native defaults are loopback. For a container, explicitly set `listen` to `0.0.0.0:8787`, publish the host port on loopback only, and set `public_base` to the address the podcast app uses. A remote app needs a deliberately configured private network and TLS terminator; this binary does not provide TLS. Keep Host unchanged through a reverse proxy and disable access logs containing capability URLs.

`community_server` is a separately configured, trusted metadata service URL for explicit `candidates` calls. It is never inferred from publisher feed data. No community request is made for private subscriptions.

## Delivery and retention

Startup and each refresh interval fetch registered feeds. The service prefetches the first two enclosures per feed; other episodes download when requested. Every enclosure is rewritten, even before a download finishes, so clients never bypass the private proxy. Failed refreshes retain the last safe feed snapshot; sources without a safe snapshot return a generic unavailable response. Pending media must still belong to that subscription's current snapshot. A changed registered feed URL blocks pending downloads until a successful refresh confirms them. Older snapshots without a registered URL also require a successful refresh before pending downloads. Removed or replaced pending versions cannot fetch upstream bytes. These checks leave already-downloaded versions unchanged.

Each media version freezes its first successfully downloaded representation. Repeated requests and byte ranges cannot fetch replacement bytes under that URL. A changed enclosure URL or expired/missing cached rendition produces a new generation on refresh. An unchanged source with retained bytes preserves the current version and explicit edit. The proxy does not probe a retained enclosure for changed bytes at the same upstream URL.

Media uses digest ETags, exact lengths, GET/HEAD, single byte ranges, If-Range and If-None-Match. Missing bound versions return expired instead of refetching different bytes. Old index records expire with configured retention; unknown versions then return not found. Cache budgets can evict bytes before their maximum age. Configuration allows at most 64 subscriptions. The private index is bounded to 5,000 retained versions and 16 MiB; a refresh exceeding either index limit retains the previous snapshot. Cache pruning does not rewrite old media URLs.

The RSS HTTP listener uses four fixed workers, one request per connection, a 10-second header deadline, 16 KiB total header limit, 64 headers, a 1 KiB target limit, and a 120-second response deadline. It rejects duplicate header names, request bodies and transfer encodings. It checks Host, rejects browser Origin headers, and exposes only `/healthz` and capability feed/media routes. All responses use private no-store caching, no-referrer, nosniff and a restrictive browser content-security policy. Unrecognized enclosure MIME types are delivered as download attachments, not executable web content. The service does not log request targets or upstream error strings.

## Tests

`cargo test --locked --test service` uses synthetic RSS, injected offline downloads, generated WAVs and loopback HTTP. It covers intact defaults, current origin-scoped credentials, credential rotation and removal, legacy credential cleanup, pending-version invalidation, fail-closed refresh, exact approvals, editorial sample preservation, immutable old versions, restoration, capabilities, ranges, explicit full-response lengths, HEAD, validators, actual edited previews, approved-version restart persistence, source changes without inherited cuts, bounded HTTP framing and CLI initialization. The MP3 integration requires local FFmpeg and uses generated synthetic audio. These tests neither fetch real feeds nor write to a community service.
