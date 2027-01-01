# Soundskip proxy

A self-hosted RSS proxy for reviewing and removing explicit audio intervals in your podcast app.

Choose it when you want to process a subscription on your own host. Original audio is the default; nothing is cut automatically. The proxy stores feed credentials locally and serves downloaded audio to your podcast app. Community lookups and invited contributions are separate, opt-in operations that send no audio or feed credentials.

## Quick start

These Unix-shell commands need Git, a stable Rust toolchain, and a native compiler/linker. For containers, use the [deployment guide](docs/deploy.md) instead. MP3 editing additionally needs local FFmpeg with `libmp3lame`; listening to originals does not.

```sh
git clone https://github.com/soundskip/proxy.git
cd proxy
cargo install --locked --path .
```

Ensure Cargo's installation directory (normally `$HOME/.cargo/bin`) is on `PATH`. Create a new private directory outside the checkout:

```sh
umask 077
mkdir -m 700 "$HOME/soundskip-private"
CONFIG="$HOME/soundskip-private/config.json"
soundskip-proxy init --config "$CONFIG"
```

Expected output: `configuration created`. Keep this shell open for the commands below. Create `$HOME/soundskip-private/source.json` in a local editor, with mode `600`, containing:

```json
{"url":"https://publisher.example/feed.xml","authorization":null,"public":false}
```

Replace the example with a feed you are entitled to process. Use the complete Authorization header value in `authorization` if required; keep credentials out of shell commands. Sources and enclosures must use public HTTPS destinations on port 443. Local-network sources, HTTP, and credentials in URL userinfo are rejected. [Download policy](docs/fetch.md).

```sh
chmod 600 "$HOME/soundskip-private/source.json"
soundskip-proxy feed add --config "$CONFIG" \
  --source-file "$HOME/soundskip-private/source.json"
```

The output is `FEED_ID SUBSCRIPTION_URL`, with random values. The URL grants access to that feed and its media: treat it as a password and keep it out of logs, screenshots, and public support requests.

```sh
soundskip-proxy refresh --config "$CONFIG"
soundskip-proxy status --config "$CONFIG"
soundskip-proxy serve --config "$CONFIG"
```

`refresh` prints `refreshed` and `prefetched` counts; a failed source can leave either count at zero without a failing exit code. The service runs in the foreground and refreshes periodically. In your podcast app on the same machine, add the printed subscription URL using its subscribe-by-URL option. Keep your original subscription until you have checked playback.

The default address is `http://127.0.0.1:8787`. On a phone, that address means the phone itself, not your host. Set up private network access and TLS using the [deployment guide](docs/deploy.md) before subscribing from another device; do not expose the default HTTP listener publicly.

## Use and maintain

Stop `serve` (or `web`, in builds that include it) with Ctrl-C before CLI administration against the same data directory. Restart afterward. The opt-in [local browser guide](docs/web.md) covers native `web --config PATH`, cut review, and its loopback-only security boundary; Docker stays headless.

- [Operating guide](docs/operations.md): inspect episodes, rotate or revoke a URL, recover failures, back up, restore, and delete local data.
- [Review and approve edits](docs/core.md#administration): preview the original, verify exact digest and clock, listen to edited joins, then explicitly approve. Restoration publishes an intact-original version without rewriting old URLs.
- [Audio formats and limits](docs/audio.md): supported WAV and MP3 clocks, lossy reencoding, and processing bounds.
- [Compare known ad fills offline](docs/alternates.md): review suggestions against local reference recordings. Sample positions use the SDK decoder clock, not the editing clock.
- [Community review](docs/community.md): public-source lookups and separately reviewed, invitation-only writes. A match never authorizes a cut.

Publisher metadata is preserved, not anonymized. After edits, chapters, transcripts, and duration metadata still refer to the original timeline. This proxy does not provide general ad classification or promise coverage.

## Development

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

Tests use synthetic fixtures and loopback or injected transports, not real feeds or user recordings. Install FFmpeg for the MP3 tests. [Service configuration and delivery contract](docs/core.md).

## License

The Soundskip proxy software is licensed under [AGPL-3.0-only](LICENSE). This license does not grant rights to podcast audio or community data. Third-party dependencies retain their own licenses.
