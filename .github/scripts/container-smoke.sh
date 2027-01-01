#!/usr/bin/env bash
set -euo pipefail

: "${RUNNER_TEMP:?RUNNER_TEMP must name a disposable private workspace}"
root=$(mktemp -d "$RUNNER_TEMP/soundskip-proxy-smoke.XXXXXX")
export COMPOSE_PROJECT_NAME=soundskip-proxy-smoke
export SOUNDSKIP_PRIVATE_DIR="$root/private"
export SOUNDSKIP_HEALTH_HOST=127.0.0.1:8787

cleanup() {
  docker compose logs --no-color || true
  docker compose down --volumes --remove-orphans || true
  sudo rm -rf -- "$root"
}
trap cleanup EXIT

sudo install -d -m 0700 -o 65532 -g 65532 "$SOUNDSKIP_PRIVATE_DIR"
docker compose config --quiet
docker compose build --pull
test "$(docker image inspect --format '{{.Config.User}}' soundskip-proxy:local)" = '65532:65532'
docker compose run --rm --no-deps proxy init --config /private/config.json

sudo python3 - "$SOUNDSKIP_PRIVATE_DIR" <<'PY'
import json
import os
import pathlib
import stat
import sys

root = pathlib.Path(sys.argv[1])
path = root / 'config.json'
for item, mode in [(root, 0o700), (path, 0o600)]:
    meta = item.stat()
    assert (meta.st_uid, meta.st_gid, stat.S_IMODE(meta.st_mode)) == (65532, 65532, mode)
settings = json.loads(path.read_text())
assert settings['listen'] == '127.0.0.1:8787'
assert settings['feeds'] == [] and settings['community_server'] is None
assert not settings['allow_mp3_reencode']
settings['listen'] = '0.0.0.0:8787'
settings['public_base'] = 'http://127.0.0.1:8787'
settings['refresh_secs'] = 3600
path.write_text(json.dumps(settings))
marker = root / 'persistence-check'
marker.write_text('synthetic-only\n')
marker.chmod(0o600)
os.chown(marker, 65532, 65532)
PY

docker compose run --rm --no-deps --entrypoint /bin/sh proxy -eu -c '
  test "$(id -u):$(id -g)" = "65532:65532"
  test -r /private/config.json && test -w /private
  test -s /etc/ssl/certs/ca-certificates.crt
  test -s /usr/share/licenses/soundskip-proxy/LICENSE
  if touch /usr/local/bin/forbidden-write 2>/dev/null; then exit 1; fi
  ffmpeg -hide_banner -loglevel error -f lavfi -i anullsrc=r=8000:cl=mono \
    -t 0.25 -c:a libmp3lame /private/codec-smoke.mp3
  ffmpeg -hide_banner -loglevel error -nostdin -protocol_whitelist file,pipe \
    -i /private/codec-smoke.mp3 -f null -
  rm /private/codec-smoke.mp3
'

docker compose up --detach --no-build --wait --wait-timeout 60
curl --noproxy '*' --fail --silent --show-error --connect-timeout 1 --max-time 3 \
  http://127.0.0.1:8787/healthz > "$root/health"
printf 'ok\n' > "$root/expected-health"
cmp "$root/expected-health" "$root/health"
for header in 'Host: wrong.invalid' 'Origin: http://127.0.0.1:8787'; do
  test "$(curl --noproxy '*' --silent --show-error --connect-timeout 1 --max-time 3 \
    --output /dev/null --write-out '%{http_code}' --header "$header" \
    http://127.0.0.1:8787/healthz)" = 403
done
test "$(curl --noproxy '*' --silent --show-error --connect-timeout 1 --max-time 3 \
  --output /dev/null --write-out '%{http_code}' http://127.0.0.1:8787/admin)" = 404
if docker compose run --rm --no-deps proxy status --config /private/config.json > "$root/locked-status" 2>&1; then
  echo 'Administration unexpectedly acquired the live service lock' >&2
  exit 1
fi

docker compose stop proxy
docker compose run --rm --no-deps proxy status --config /private/config.json > "$root/status-before"
docker compose run --rm --no-deps proxy refresh --config /private/config.json
docker compose run --rm --no-deps proxy prune --config /private/config.json

# Subscription administration is offline; never refresh this reserved test URL.
sudo python3 - "$SOUNDSKIP_PRIVATE_DIR/source.json" <<'PY'
import os
import sys
with open(sys.argv[1], 'x', opener=lambda p, f: os.open(p, f, 0o600)) as output:
    output.write('{"url":"https://synthetic.invalid/feed.xml","authorization":null,"public":false}')
os.chown(sys.argv[1], 65532, 65532)
PY
docker compose run --rm --no-deps proxy feed add --config /private/config.json \
  --source-file /private/source.json > "$root/added"
feed=$(awk '{print $1}' "$root/added")
test "${#feed}" = 64
docker compose run --rm --no-deps proxy feed rotate --config /private/config.json \
  --feed "$feed" > "$root/rotated"
if cmp -s "$root/added" "$root/rotated"; then
  echo 'Capability rotation did not change the subscription' >&2
  exit 1
fi
docker compose run --rm --no-deps proxy feed remove --config /private/config.json --feed "$feed"
docker compose run --rm --no-deps proxy status --config /private/config.json > "$root/status-after"
cmp "$root/status-before" "$root/status-after"

docker compose down
docker compose up --detach --no-build --wait --wait-timeout 60
docker compose stop proxy
docker compose run --rm --no-deps --entrypoint /bin/sh proxy -eu -c '
  test "$(cat /private/persistence-check)" = synthetic-only
  test -s /private/data/state.json
'
sudo python3 - "$SOUNDSKIP_PRIVATE_DIR/config.json" <<'PY'
import json
import sys
settings = json.load(open(sys.argv[1]))
assert settings['refresh_secs'] == 3600
assert settings['listen'] == '0.0.0.0:8787'
assert settings['feeds'] == []
PY
