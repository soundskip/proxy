# Self-host the proxy

Docker runs the proxy as a headless, opt-in service for one trusted local administrator. Native builds can also offer a separate [loopback-only browser editor](web.md). It keeps publisher credentials and downloaded audio on your host. The default output is the intact original; editing requires approval for exact original bytes and explicit decoded-clock cuts. Community proposals do not authorize edits.

## Docker setup

Use Docker Engine with the Compose v2 plugin on Linux. Docker Desktop also needs access to the chosen host directory. The image builds from this repository alone and includes FFmpeg and TLS certificate roots. The proxy software's [license](../LICENSE) is included at `/usr/share/licenses/soundskip-proxy/LICENSE`. These commands build a local image; they do not pull a published Soundskip release or deploy a public service.

From the repository root:

```sh
export SOUNDSKIP_PRIVATE_DIR="$HOME/.local/share/soundskip-proxy"
sudo install -d -m 0700 -o 65532 -g 65532 "$SOUNDSKIP_PRIVATE_DIR"
docker compose config --quiet
docker compose build --pull
docker compose run --rm --no-deps proxy init --config /private/config.json
```

Keep `SOUNDSKIP_PRIVATE_DIR` set to the same absolute directory for every Compose command. The bind mount must already exist; Compose refuses to create a permissive directory for you. All container commands run as UID:GID `65532:65532`, including initialization. There is no root entrypoint or automatic ownership repair. On rootless or user-namespace-remapped Docker, use the corresponding mapped host ownership instead. On SELinux hosts, give this dedicated directory the appropriate private container label. Do not solve permission errors with `chmod 777`, privileged mode, or a Docker socket mount.

Initialization creates a mode-0600 configuration with native loopback defaults. Change only the container listener; keep the externally advertised address on host loopback:

```sh
sudo python3 - "$SOUNDSKIP_PRIVATE_DIR/config.json" <<'PY'
import json
import sys
path = sys.argv[1]
with open(path) as source:
    settings = json.load(source)
settings['listen'] = '0.0.0.0:8787'
settings['public_base'] = 'http://127.0.0.1:8787'
with open(path, 'w') as output:
    json.dump(settings, output, indent=2)
    output.write('\n')
PY

docker compose up --detach --no-build --wait --wait-timeout 60
curl --noproxy '*' --fail http://127.0.0.1:8787/healthz
```

The health response is `ok`. This checks the listener and configuration, not publisher availability or successful media processing. With no subscriptions, startup makes no publisher or community requests. The image does not initialize itself: a missing, insecure, or invalid config fails startup.

## Private administration

Stop the service before any administrative command or config change. The cache has a single-process lock, and settings are loaded at startup. Use the same image, UID, and mount for administration:

```sh
docker compose stop proxy
docker compose run --rm --no-deps proxy status --config /private/config.json
docker compose run --rm --no-deps proxy prune --config /private/config.json
docker compose up --detach --no-build --wait --wait-timeout 60
```

To add a subscription, stop the service and create a private source file:

```sh
docker compose stop proxy
sudo install -m 0600 -o 65532 -g 65532 /dev/null "$SOUNDSKIP_PRIVATE_DIR/source.json"
sudoedit "$SOUNDSKIP_PRIVATE_DIR/source.json"
```

Enter your publisher URL and, if needed, its complete Authorization header value. Leave `public` false for private feeds. This example uses a reserved placeholder that you must replace:

```json
{
  "url": "https://publisher.example/private-feed.xml",
  "authorization": null,
  "public": false
}
```

```sh
docker compose run --rm --no-deps proxy feed add --config /private/config.json \
  --source-file /private/source.json
sudo rm -- "$SOUNDSKIP_PRIVATE_DIR/source.json"
docker compose up --detach --no-build --wait --wait-timeout 60
```

The command prints the feed ID and a capability URL. Add that URL to a podcast app that can reach the advertised address. Treat it as a password. `feed list` and `feed rotate` also print secrets; keep terminal captures and shell automation output private. To revoke a leaked URL, stop the service, run `feed rotate --config /private/config.json --feed ID`, then restart and update the app. `feed remove` revokes the subscription. Never put source credentials in command arguments, environment variables, bug reports, or Compose files.

The Docker deployment remains headless: keep `serve` as its command and do not forward or publish an administrator port. See [core administration](core.md) for original previews, exact-digest approvals, restores, and explicit community commands. Preview and approval files should also live below `/private` with private permissions so the container can access them. MP3 re-encoding is disabled until `allow_mp3_reencode` is explicitly enabled. FFmpeg processes local files only in the proxy's media pipeline; the application restricts its protocols rather than asking FFmpeg to fetch publisher URLs.

## Network and authentication

Compose publishes only `127.0.0.1:8787`. That address is usable by apps on the same host, not by a phone on another machine. Native `serve` also binds loopback by default. The container listener uses `0.0.0.0` solely because Docker forwards traffic through its network interface. Other containers on that Docker network can reach the listener; do not join untrusted containers to it.

Requests must carry the exact `Host` authority from `public_base`, including a configured non-default port. Even health requests obey this rule. For another private endpoint, set `public_base` to the listener-accessible origin, configure a VPN or authenticated TLS reverse proxy, and set `SOUNDSKIP_HEALTH_HOST` to its authority before running Compose. Preserve that exact Host header through the reverse proxy, route from `/`, and allow only the delivery routes described in `docs/core.md`. Forwarded-host headers do not replace the check. Remove the default host publication only when an explicitly configured private frontend provides access; do not change it to a public wildcard as a shortcut.

RSS feed and media paths contain revocable bearer capabilities. The RSS listener has no account login, HTTP admin token, or independent health authentication. The Host check is not authentication. Disable frontend access logs containing paths, avoid third-party analytics, and keep capability URLs out of browser history sync and public monitoring. A trusted capability holder can read feed metadata, which may retain private publisher links. Rewriting enclosures does not anonymize an RSS feed. Apps that send subscription URLs to their own cloud service can disclose the capability there.

Publisher downloads require public HTTPS destinations, validate DNS and redirects, and do not use environment HTTP proxies. Private, loopback, link-local, and reserved network destinations are rejected; a private-network publisher or a locally hosted synthetic feed is not a supported production source. Use the offline test injection points for simulations rather than weakening network policy. Keep container egress limited to the public publishers you intentionally subscribe to and any explicitly configured community service. Container network policy remains the host administrator's responsibility.

`community_server` is null by default. Private sources must remain `public:false`; enabling an explicit community upstream does not make them public. Audio and feed credentials are never uploaded to the community service. Community evidence is display-only unless the local administrator separately approves an edit. Contribution commands require explicit operator action.

## Storage and resources

The private mount contains `config.json`, `data/state.json`, the disposable media cache under `data/cache`, and any administrator-created preview or approval files. Keep the entire directory private, including backups. A host administrator or Docker administrator can read it; container isolation does not protect against either.

Default application limits are:

| Setting | Default |
| --- | --- |
| Published media cache | 1 GiB |
| Cache maximum age | 7 days |
| Single feed response | 2 MiB |
| Single downloaded media file | 256 MiB |
| Refresh interval | 30 minutes |
| Startup/periodic prefetch | First two episodes per feed |

Other enclosures download on demand. Cache size is not a filesystem quota: state, saved XML, downloads in progress, and decoded/edit staging files need extra space. MP3 decoding can use files up to 2 GiB each. Reserve several GiB beyond the published-cache budget and use a host filesystem quota if a hard disk limit is required. Preview files you export are not evicted by cache pruning. Original bytes must remain available to approve an edit; expired or missing old versions return an expired response rather than serving new bytes at an old URL.

Compose caps the service at 2 CPUs, 1 GiB memory with no extra swap allowance, and 128 processes. It uses a read-only root filesystem, no Linux capabilities, no privilege escalation, a 64 MiB temporary filesystem, and bounded Docker logs. Media staging uses the private disk volume. Larger episodes may need higher memory or disk limits; an out-of-memory kill or full disk can interrupt service. Raising limits does not authorize broader network access or automatic editing. `unless-stopped` restarts a crashed process; an unhealthy-but-running container is reported as unhealthy, not automatically restarted by Docker.

Back up config and persistent state together while stopped. The cache can be discarded, but doing so invalidates media links whose exact bytes are gone and can require fresh review. Keep the same private mount when rebuilding or recreating containers. `docker compose down` preserves this bind directory. Before upgrading, stop the service, take a private backup, rebuild, and start with `--wait`; retain the previous image and backup for rollback. Do not run old and new versions concurrently on the directory.

## Native operation

Install Rust 1.98.0 or newer and local FFmpeg, then build without any sibling repository checkout:

```sh
CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --locked --release --bin soundskip-proxy
install -d -m 0700 "$HOME/.local/share/soundskip-proxy-native"
target/release/soundskip-proxy init --config "$HOME/.local/share/soundskip-proxy-native/config.json"
target/release/soundskip-proxy serve --config "$HOME/.local/share/soundskip-proxy-native/config.json"
```

Native files belong to your OS user, not UID 65532. Keep the default `127.0.0.1:8787` RSS listener and run CLI administration as that same user with the service stopped.

For a build that includes browser administration, stop `serve` and run this instead in a private terminal on the browser's machine:

```sh
target/release/soundskip-proxy web --config "$HOME/.local/share/soundskip-proxy-native/config.json"
```

`web` runs RSS too; do not run both commands on the same data directory. Open its terminal-only startup link, and reopen that same link after a page reload. Do not capture startup stdout in logs, reverse-proxy the editor, or forward its loopback port through Docker. [Browser operation and limits](web.md).

## Verification and CI

Required job `check` runs formatting, clippy, native tests with FFmpeg, and a real Docker build and Compose smoke. The smoke initializes a mode-0600 synthetic config on an actual mode-0700 private bind mount, verifies the non-root user and read-only filesystem, processes synthetic silence with local FFmpeg, checks `/healthz` and Host/Origin rejection, exercises offline subscription administration, and recreates the service to verify persistence. It uses no real feeds, recordings, or public writes. Run it manually only in a disposable Linux Docker environment with passwordless sudo and `RUNNER_TEMP` set to a private temporary directory:

```sh
bash .github/scripts/container-smoke.sh
```

The workflow uses read-only permissions, commit-pinned Actions, no persisted checkout credentials, and no release, image push, shared build cache, or artifact upload. Run pull request checks only on disposable GitHub-hosted runners with synthetic inputs. Review workflow changes before approving outside contributions. Keep fork write tokens and secrets disabled in the repository settings. Never use `pull_request_target` to execute a PR checkout or run this private service on a public runner with real config.
