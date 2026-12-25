#!/usr/bin/env bash
# Runs the flequit-server tests, the PostgreSQL ones included.
#
#   ./scripts/test-server-postgres.sh [cargo test arguments]
#
# With FLEQUIT_TEST_POSTGRES_URL set (postgres://user:password@host/postgres,
# a user that may create databases), that server is used. Without it, a
# throwaway server is started from the installed PostgreSQL binaries and
# removed afterwards. Every test creates and drops its own database.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [[ -z "${FLEQUIT_TEST_POSTGRES_URL:-}" ]]; then
  # Debian and Ubuntu keep the server binaries off PATH.
  newest="$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1 || true)"
  PATH="$PATH${newest:+:$newest}"
  if ! command -v initdb >/dev/null; then
    echo "PostgreSQL is not installed; install it or set FLEQUIT_TEST_POSTGRES_URL." >&2
    exit 1
  fi

  # PostgreSQL refuses to run as root.
  as_server=()
  if [[ "$(id -u)" == 0 ]]; then
    as_server=(runuser -u postgres -- env "PATH=$PATH")
  fi
  dir="$(cd / && "${as_server[@]}" mktemp -d)"
  port="${FLEQUIT_TEST_POSTGRES_PORT:-54329}"
  stop() {
    (cd / && "${as_server[@]}" pg_ctl -D "$dir/data" -m immediate stop >/dev/null 2>&1) || true
    rm -rf "$dir"
  }
  trap stop EXIT
  (
    cd /
    "${as_server[@]}" initdb -D "$dir/data" -U postgres -A trust >/dev/null
    "${as_server[@]}" pg_ctl -D "$dir/data" -l "$dir/log" -w \
      -o "-p $port -c listen_addresses=127.0.0.1 -k $dir -c max_connections=300 -c fsync=off" \
      start >/dev/null
  )
  export FLEQUIT_TEST_POSTGRES_URL="postgres://postgres@127.0.0.1:$port/postgres"
fi

cargo test -j 4 -p flequit-server --features postgres "$@"
