# Local browser administration

The opt-in `web` command runs private RSS delivery and a local browser editor in one native process. `serve` remains the headless RSS command. This guide covers the browser integration work, not a published release: check `soundskip-proxy --help` for `web` before following it.

## Start on your host

Use the native [installation and private configuration](../README.md#quick-start). Stop any existing `serve` or `web` process for that data directory, then run this in a private, interactive terminal on the same machine as your browser:

```sh
CONFIG="$HOME/soundskip-private/config.json"
soundskip-proxy web --config "$CONFIG"
```

Startup prints a private launch URL to terminal stdout, shaped like `http://127.0.0.1:PORT/#TOKEN`. Open that exact link. The administrator port defaults to an available ephemeral IPv4 loopback port; `--port PORT` selects a fixed local port. It does not change the RSS listener or the subscription URLs configured by `listen` and `public_base`.

The token comes only from that startup link. The page removes the fragment immediately and holds the token in page memory, without cookies, local storage, or session storage. On reload, reopen the same terminal link; the fragment-free address alone cannot authenticate. After restarting the process, use its new link. Keep the terminal private: do not redirect startup stdout to logs, use a shared terminal recording, or paste the link into support reports. Use a browser profile you trust; fragment removal is not a guarantee against browser extensions or history synchronization.

Keep the process running for RSS playback. Ctrl-C stops both listeners. Use one process per data directory; stop it before CLI administration, manual configuration edits, backups, or maintenance. In-page operations use the running process and do not require a restart.

## Manage subscriptions

- Choose **Add podcast** and enter the publisher feed URL. If needed, expand publisher credentials and enter the complete Authorization header. This creates a private subscription only and fetches and validates the feed before adding it.
- Choose **Copy feed link** and subscribe by URL in your podcast app. This capability is different from the administrator launch link: anyone with it can read that feed and its media. Copying happens only on request; a manual-copy field is available if clipboard access fails.
- Use **Manage feed** to refresh, rotate the link, or remove the subscription. Rotation revokes old feed and media capabilities; copy the replacement link into your app. Removal disables the subscription but leaves cached audio to expire normally. Neither action recalls app downloads.
- Use **Settings** for cache size, maximum age, opt-in MP3 re-encoding, and the trusted community server. Saving a community server sends no community request. The cache limit counts published media, not all disk usage; reserve extra space for decoded review files. [Storage and recovery](operations.md#storage-and-limits).

Subscription creation with `public:true` remains a stopped-service CLI operation using a private source file. Do not mark a private or tokenized source public to enable community controls.

Artwork is optional. The host fetches only direct publisher artwork on the registered feed's HTTPS origin, with no URL credentials, query, or fragment. It accepts JPG/JPEG and PNG only, up to 1 MiB, without Authorization or redirects, subject to the public-network download policy. Cross-origin/CDN, authenticated, oversized, and unsupported artwork falls back to a title initial. The browser receives artwork through the authenticated local API, never from the publisher directly.

## Review a cut

1. Open an episode. The host stages a decoded original privately on disk; the waveform and playback use that original, not community evidence.
2. Listen and choose **Start cut**, or drag a selection on the waveform. Move the boundaries with their handles or edit their timestamps. Arrow keys on a handle adjust 100 ms; Shift adjusts one second. Enter opens timestamp editing. Zoom and the visible-window control change the view without changing the cut.
3. Choose **Preview cut** and listen through the entire join. The preview joins up to three seconds before and after the selected interval. **Approve locally** stays disabled until this exact preview finishes; changing the cut requires a new preview.
4. Approve only the cut you reviewed. Approval binds to the exact original bytes, clock, episode version, and interval. It publishes a new media URL; refresh the subscription and redownload in your app if it retained an older copy.

**Restore original** requires confirmation and the retained original bytes. It publishes another immutable version rather than rewriting old edited URLs. Expired originals cannot be restored by substituting a fresh download. Existing multi-cut edits are restore-only in the browser; the editor handles one cut at a time. Use the [CLI approval workflow](core.md#administration) for multi-cut administration.

Drafts live only in page memory, keyed by immutable episode version. Reloading loses them. A changed download requires review of the new audio; an old draft is not transferred to it. Use a single active editor. Leaving the editor stops audio and closes its review session. Waveform windows are bounded to five minutes; original playback uses consecutive chunks of at most 12 seconds, not a full browser download.

Only the [supported WAV and MP3 formats](audio.md) are editable. MP3 needs local FFmpeg and explicit re-encoding permission. The browser's PCM join checks boundaries; it does not promise identical quality, encoder delay, or padding in the final lossy MP3. Cuts do not retime publisher chapters, transcripts, or duration metadata. Unsupported originals can still be delivered intact.

## Public-only community review

The community screens are a separate integration step. If your build lacks them, use the [existing invitation-only CLI workflow](community.md); configuring a server alone does not enable sending.

In a build with these screens, community review is available only for subscriptions explicitly created as public and a saved, trusted community server. Nothing contacts that server until you request it. A manual lookup first explains that it sends the public episode key to the displayed server. Evidence is for inspection only: it never selects a cut or converts evidence clocks into an approval.

Load an existing plain invitation token file with **Add invitation** in service settings. The credential stays in page memory, scoped to that service, and is forgotten on settings changes or reload. There is no signup or public intake.

Prepare a submission only from a manually selected supported PCM WAV interval; browser MP3 contributions are unsupported. Votes and reports require an observation ID whose association you have independently verified. Review the exact outgoing JSON and destination before sending. Each review requires explicit confirmation that the material is public, you hold an invitation, and you have contribution rights. Preparation sends nothing; only confirmed send attaches the service-scoped invitation credential. No audio, feed credentials, publisher URLs, local paths, listening history, or original-byte digest is sent to the community server.

After an uncertain result, retry only the same reviewed operation explicitly in the same session. There is no automatic retry or persistent pending browser operation. A changed destination, original, or selection requires review again. Acceptance does not authorize a local cut or promise published coverage. Keep local edit approval separate.

## Deployment boundary and safety

The administrator listener accepts only IPv4 loopback clients with the exact `127.0.0.1:PORT` Host, same-origin API requests, and the bearer token. API commands use authenticated JSON POSTs and private no-store responses. Assets, fonts, scripts, and styles are local; the browser makes no remote web calls. Publisher fetching and explicitly requested community traffic run on the host. There are no analytics, remote scripts, or remote font requests.

There is no remote administrator port. Do not reverse-proxy, tunnel, or Docker-forward the administrator listener. The [Docker deployment](deploy.md) stays headless with `serve`; its private-network/TLS guidance applies only to RSS delivery. A phone can use that deliberately configured RSS endpoint, not the local editor address. Responsive layouts do not imply remote administration support.

Do not run `web` under a log-capturing supervisor or expose terminal stdout through a status dashboard. Keep source credentials, launch links, subscription links, invitation tokens, exported previews, and backups out of logs and screenshots. Browser error messages are deliberately sanitized; use [local recovery checks](operations.md#refresh-and-recover) without publishing configuration or private paths. Review staging consumes private disk outside the published-cache budget; interrupted processes can leave scratch files for the next review to recover.

## Identity and font licenses

The interface uses the supplied [Soundskip identity](https://github.com/soundskip/brand), with local DM Sans by the DM Sans Project Authors and Fraunces by the Fraunces Project Authors. Both fonts use the SIL Open Font License 1.1. Their complete notices ship with the embedded assets as `src/web/dm-LICENSE.txt` and `src/web/fraunces-LICENSE.txt` and are available from the same-named local asset routes. Preserve those notices when redistributing the fonts. The software remains [AGPL-3.0-only](../LICENSE); brand attribution does not grant a trademark license or rights to podcast audio.
