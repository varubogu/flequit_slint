#!/usr/bin/env bash
# Starts the container image of the sync server the way deploy/server does and
# checks that it answers, keeps its data and stops cleanly.
#
#   ./scripts/test-server-container.sh
#
# Tests the image `flequit-server`; build it first (docs/ja/develop/commands.md).
# Uses volumes of its own and removes them; a server that runs is left alone.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

dir="$(mktemp -d)"
mkdir "$dir/config"
cp deploy/server/config/flequit-server.example.toml "$dir/config/flequit-server.toml"
# The server runs as another user, and mktemp lets in nobody but this one.
chmod -R a+rX "$dir"
cat >"$dir/override.yaml" <<EOF
services:
  server:
    image: flequit-server
    ports: ["127.0.0.1::8080"]
    volumes: ["$dir/config:/etc/flequit:ro"]
EOF

export FLEQUIT_DOMAIN=localhost
compose() {
  docker compose -p "flequit-test-$$" -f deploy/server/compose.yaml -f "$dir/override.yaml" "$@"
}
fail() {
  echo "FAILED: $1" >&2
  compose logs server >&2 || true
  exit 1
}
clean_up() {
  compose down --volumes >/dev/null 2>&1 || true
  rm -rf "$dir"
}
trap clean_up EXIT

start() {
  compose up -d --no-build server
  url="http://$(compose port server 8080)"
  for _ in $(seq 30); do
    if curl -fsS "$url/v1/server" >/dev/null 2>&1; then return; fi
    sleep 1
  done
  fail "the server does not answer"
}

compose run --rm --no-deps server generate-key /keys/storage.key
if compose run --rm --no-deps server generate-key /keys/storage.key 2>/dev/null; then
  fail "the storage key was overwritten"
fi

start
for path in "" pkg/flequit_web.js pkg/flequit_web_bg.wasm pkg/japanese.ttf; do
  curl -fsS -o /dev/null "$url/app/$path" || fail "/app/$path is missing"
done

invite="$(compose exec -T server flequit-server invite)"
# What the login page would send. Nothing takes the code that comes back.
curl -fsS -o /dev/null "$url/v1/auth/register" \
  -H "Origin: https://sync.example.com" \
  --data-urlencode "email=somebody@example.com" \
  --data-urlencode "password=correct horse battery staple" \
  --data-urlencode "invite=$invite" \
  --data-urlencode "redirect_uri=http://127.0.0.1:1/callback" \
  --data-urlencode "state=x" \
  --data-urlencode "code_challenge=47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU" \
  --data-urlencode "code_challenge_method=S256" \
  --data-urlencode "device_id=00000000-0000-4000-8000-000000000001" ||
  fail "cannot register"
before="$(compose exec -T server flequit-server accounts)"
[[ "$before" == *somebody@example.com* ]] || fail "the account is missing"

compose stop server
[[ "$(docker inspect -f '{{.State.ExitCode}}' "$(compose ps -aq server)")" == 0 ]] ||
  fail "the server did not stop by itself"

# A new container on the same volumes, as after an update.
compose rm -f server
start
[[ "$(compose exec -T server flequit-server accounts)" == "$before" ]] || fail "the data did not survive"

echo "ok"
