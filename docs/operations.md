# Operating the private proxy

Use this guide after the [quick start](../README.md#quick-start). These examples use a Unix shell and the native installation. For container commands, ownership, networking, and resource limits, see [deployment](deploy.md).

## Stop before administration

Run one process per data directory on local storage with working file locks. Stop `serve` or `web` before manual configuration changes or any CLI administration, including adding feeds, checking status, refreshing, pruning, and reviewing edits. In builds with [browser administration](web.md), in-page operations use the running `web` process. A competing CLI process fails with `cache or state unavailable; stop any other instance`. Do not remove the lock or run multiple replicas against the same volume. Restart to apply changes.

```sh
CONFIG="$HOME/soundskip-private/config.json"
soundskip-proxy status --config "$CONFIG"
soundskip-proxy feed list --config "$CONFIG"
```

`status` prints safe counts. `feed list` prints local IDs and secret subscription URLs; use a trusted terminal. Set `FEED_ID` to the first field for your subscription, then inspect its episodes:

```sh
soundskip-proxy status --config "$CONFIG" --feed "$FEED_ID"
```

Episode entries contain a local `id`, immutable `version`, original-byte `digest`, and `edited` flag. A null digest means the original has not been downloaded. IDs are local handles, not public episode identity. A successful download does not prove that the publisher supplied the intended complete episode.

## Protect subscription URLs

Anyone with a capability URL can read the subscription and its media. There is no separate app password. The separate browser startup link grants administration and must also stay private; its token is not a subscription capability. Never capture `web` startup stdout in logs. Config, source files, state, and backups also contain sensitive feed information. Use private storage, an unprivileged account, and mode `600` files in mode `700` directories on Unix; use equivalent private ACLs elsewhere. Keep exports, approval files, and editor backup files private too.

Use a private network and a TLS terminator for other devices. Set `public_base` to the exact address the app uses, preserve its Host authority through the reverse proxy, and disable request/access logs containing URL paths. The binary itself does not provide TLS. An app provider may learn or store the URL when syncing subscriptions; use an app whose subscription handling you trust. Publisher descriptions and other preserved metadata may contain private links. The proxy is not an anonymizer.

After a suspected URL leak, stop the service and rotate the capability:

```sh
soundskip-proxy feed rotate --config "$CONFIG" --feed "$FEED_ID"
```

Replace the subscription URL in your app with the printed URL, then restart `serve`. Rotation revokes the prior capability on both feed and media routes. It cannot erase feed contents or audio already downloaded by an app. Previously copied URLs in backups remain secrets.

## Refresh and recover

```sh
soundskip-proxy refresh --config "$CONFIG"
soundskip-proxy status --config "$CONFIG" --feed "$FEED_ID"
soundskip-proxy serve --config "$CONFIG"
```

A refresh fetches registered feeds and prefetches their first two enclosures. Other episodes download when requested. `serve` also refreshes at startup and on its configured interval. The `refreshed` and `prefetched` counts describe successes, not a per-source error report; zero can occur with exit status zero.

A failed or unsafe refresh preserves the last safe snapshot. Without one, the feed is unavailable. A failed media download never redirects the app to the publisher as a fallback. Check the private source file/configuration locally, network access, HTTPS and DNS policy, file permissions, disk space, and configured limits. Do not paste source URLs, credentials, request targets, or configuration into diagnostics. The fetcher intentionally ignores environment proxy settings and rejects private-network destinations; there is no production bypass. [Fetch details](fetch.md).

Every enclosure stays behind the proxy, including episodes not yet downloaded. Once a version binds to bytes, it cannot serve replacement bytes. Missing or expired bound media returns an expiry response rather than refetching under the old URL; removed index records return not found. Refresh the feed to obtain a new version when cached bytes are gone. A refresh with the same source URL and retained bytes keeps its selection, including an approved edit; it does not probe that upstream URL for changed content.

## Review edits and return to originals

Original playback is the default. Unknown community data, a missing match, or a processing failure does not authorize a cut. A rejected approval leaves the current selection unchanged, including any edit you previously approved. Use the [browser workflow](web.md#review-a-cut) for a single cut, or the [CLI approval workflow](core.md#administration) to create a decoded preview, bind a private approval file to the exact original-byte digest and clock, preview the edited joins, and approve only after listening.

Only signed 16-bit mono 8 kHz PCM WAV and supported MP3 are editable. MP3 editing requires `allow_mp3_reencode:true` and local FFmpeg; it is lossy, with possible encoder delay/padding. An encoded MP3 community clock is not a decoded-preview approval clock. Unsupported originals can still be delivered intact; editing support is narrower than playback delivery. [Audio contract](audio.md).

To select the intact original again, set `EPISODE_ID` to the local episode `id` from status and run:

```sh
soundskip-proxy restore --config "$CONFIG" \
  --feed "$FEED_ID" --episode "$EPISODE_ID"
```

Restart the service, refresh the subscription in your app, and redownload that episode if the app retained an older copy. `restore` needs the retained original and publishes a new media URL. It does not mutate an old edited URL or recall a download. If the original has expired, restore fails rather than inventing replacement bytes. Cuts leave publisher chapter, transcript, and duration metadata on the original timeline.

## Storage and limits

`init` creates `config.json` and sets `data_dir` to the absolute `data` directory beside it. The service keeps `state.json` and a disposable `cache` below `data_dir`. Use a dedicated directory, not a shared folder or network filesystem. Configuration is versioned JSON; unknown fields and invalid bounds fail validation. See the [full configuration](core.md#configuration).

| Setting | Default | Accepted bound |
| --- | --- | --- |
| `max_cache_bytes` | 1,073,741,824 (1 GiB) | 1 byte to 1 TiB |
| `max_age_secs` | 604,800 (7 days) | 1 second to 365 days |
| `max_feed_bytes` | 2,097,152 (2 MiB) | 1 byte to 16 MiB |
| `max_media_bytes` | 268,435,456 (256 MiB) | 1 byte to 16 GiB, no larger than cache budget |
| `refresh_secs` | 1,800 (30 minutes) | 30 seconds to 7 days |

There are at most 64 subscriptions and 1,000 usable episodes per feed. Independently of the download setting, the RSS parser caps input/output at 4 MiB, nesting at 128 levels, and accumulated text per field at 16 KiB. Raising `max_feed_bytes` above 4 MiB does not raise that parser ceiling. The service index allows 5,000 retained versions and 16 MiB; an over-limit refresh preserves the previous snapshot. The cache separately allows 16,384 active or retired IDs. Reaching that bound needs an intentional stopped-service cache reset, not an increased byte budget; consult the [cache contract](store.md) before recovery.

The cache budget counts published audio bytes, not state, metadata, temporary files, backups, or previews. It is not a disk quota. Pruning removes expired, unleased media, then the oldest unleased media needed to fit the budget. Bytes can disappear before their maximum age. Space held by active readers can prevent a new publication. Allow extra disk for download staging and decoded/edit/verification copies, which can reach several GiB. Audio processing has independent bounds: encoded MP3 input at most 256 MiB, decoded PCM stages and previews at most 2 GiB, and at most 4,096 cuts. Increasing download limits does not expand those bounds. [Processing limits](audio.md#bounds-and-failures).

Apply configured retention while stopped:

```sh
soundskip-proxy prune --config "$CONFIG"
```

Pruning is not a secure-delete operation and does not remove source credentials or reset old URL meanings. Do not manually modify cache blobs, tombstones, or `state.json`.

## Back up and restore

Stop the service and every CLI process before copying. Back up the configuration and entire `data_dir` together to preserve credentials, capability URLs, snapshots, approvals, and retained media. Copy permissions and read-only blob modes. With the unmodified quick-start paths:

```sh
BACKUP="$(mktemp -d "$HOME/soundskip-backup.XXXXXXXX")"
cp -a "$CONFIG" "$BACKUP/config.json"
cp -a "$HOME/soundskip-private/data" "$BACKUP/data"
```

Store the backup privately and encrypt it if it leaves the host. Include any source, approval, exported original, preview, pending community operation, and invitation credential files you need; those may live outside `data_dir`. A config-only backup does not preserve edits or old media. A backup does not extend retained media's expiry time.

For recovery, keep the service stopped and preserve the failed directory separately. Restore the backed-up config and data into clean private locations with their original permissions and ownership. Set the restored config's absolute `data_dir` to that restored data location if the host/path changed. Keep `public_base` unchanged if clients should retain their URLs. Run `status` before starting `serve`; opening the cache validates retained media and fails closed on corruption. Recheck a feed and original/edit selection locally. Avoid combining state from one backup with media from another.

Restoring an older configuration also restores its older capability secrets and can re-enable a URL you revoked later. Rotate affected feeds before starting the restored service. Deleting the backup is necessary if you intend to delete all copies of those secrets.

## Remove a subscription or all local data

While stopped, revoke one subscription and remove its feed snapshot/version records:

```sh
soundskip-proxy feed remove --config "$CONFIG" --feed "$FEED_ID"
```

Restart for remaining subscriptions. Removed feed and media routes no longer authorize access, but cached bytes remain until retention evicts them. `prune` does not guarantee immediate removal of that subscription's bytes. Delete its separate source file and any exports, previews, approval files, pending operations, or credentials that you no longer need. The app may retain downloads and subscription copies.

For immediate removal of all proxy-managed local data, keep the service stopped, verify the exact `data_dir` in the configuration, and delete that dedicated directory and the configuration using your OS's file tools. Also delete private source files, review exports, backups, and unused invitation credentials wherever you stored them. Check paths before deletion; do not delete a shared parent directory. Reinitialize in a fresh private directory to start over. Ordinary filesystem deletion is not guaranteed secure erasure on SSDs, snapshots, or backup systems, and cannot recall copies on other devices.

## Keep community actions separate

Subscriptions default to `public:false`; the RSS service makes no automatic community lookups or writes. Marking a subscription `public:true` permits explicit candidate lookup when a trusted `community_server` is configured. That read reveals a public episode key to the metadata server, not audio or feed credentials. Keep private/tokenized source identities local, including hashed identities.

Contributions require an existing invitation, public material you are authorized to contribute, and separate prepare, review, and confirmed-send steps. Builds with the [public-only community screens](web.md#public-only-community-review) keep the same explicit review boundary; other builds use the CLI. Preparation sends nothing. Flags assert existing permission; they do not create rights or enrollment. There is no public intake, automatic contribution, or automatic approval from a match. Follow [local review and invited contributions](community.md) only if you deliberately choose that workflow. Keep pending files for explicit retry after uncertain results; do not create fresh submissions blindly.
