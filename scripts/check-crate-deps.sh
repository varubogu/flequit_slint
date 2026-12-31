#!/usr/bin/env bash
# Verifies the architectural invariants that the compiler cannot enforce.
#
#   ./scripts/check-crate-deps.sh
#
# 1. Crate dependency direction (no crate depends on a later layer).
# 2. Platform conditional compilation is confined to flequit-platform.
# 3. The UI and the domain layer reach neither storage nor a Tokio runtime.
# 4. No other crate changes the features of what the app is built from.
#
# See docs/ja/develop/design/ui/layers.md and
#     docs/ja/develop/design/backend/rust-guidelines.md

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

failures=0

fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

pass() {
  echo "ok:   $*"
}

# --- 1. Forbidden direct dependencies -------------------------------------
#
# Declared in Cargo.toml, so violations are caught before they compile.

check_no_dep() {
  local crate="$1" forbidden="$2"
  # The folder under crates/ says who uses the crate.
  local manifest
  manifest="$(echo crates/*/"$crate"/Cargo.toml)"

  if [[ ! -f "$manifest" ]]; then
    fail "no Cargo.toml for $crate under crates/"
    return
  fi

  if grep -qE "^[[:space:]]*${forbidden}([[:space:]]*=|\.workspace)" "$manifest"; then
    fail "$crate must not depend on $forbidden (see $manifest)"
  else
    pass "$crate does not depend on $forbidden"
  fi
}

# The UI talks to the core facades and gets the repositories from flequit-app. It
# never knows the storage or a repository trait.
check_no_dep flequit-ui flequit-infrastructure
check_no_dep flequit-ui sea-orm
check_no_dep flequit-ui flequit-infrastructure-sqlite
check_no_dep flequit-ui flequit-infrastructure-automerge
check_no_dep flequit-ui flequit-repository

# The browser's entry point only joins the UI and the browser's storage. Everything
# that stores or syncs natively has no wasm backend.
for forbidden in flequit-core flequit-repository flequit-query flequit-sync flequit-server \
                 flequit-infrastructure flequit-infrastructure-automerge \
                 flequit-infrastructure-sqlite flequit-infrastructure-remote \
                 sea-orm automerge ureq reqwest; do
  check_no_dep flequit-web "$forbidden"
done

# The domain layer must not know about persistence implementations.
check_no_dep flequit-core flequit-infrastructure
check_no_dep flequit-core flequit-infrastructure-sqlite
check_no_dep flequit-core flequit-infrastructure-automerge

# Core and the UI also build for the browser, which has no database.
check_no_dep flequit-core sea-orm
check_no_dep flequit-repository sea-orm
check_no_dep flequit-repository tokio

# Nothing below the UI may depend on Slint.
for crate in flequit-platform flequit-model flequit-query \
             flequit-repository flequit-core flequit-infrastructure flequit-infrastructure-sqlite \
             flequit-infrastructure-automerge flequit-settings; do
  check_no_dep "$crate" slint
done

# The app and the sync server answer queries with the same pure computations.
for forbidden in tokio sea-orm automerge flequit-repository flequit-core \
                 flequit-platform flequit-infrastructure \
                 flequit-infrastructure-automerge flequit-infrastructure-sqlite; do
  check_no_dep flequit-query "$forbidden"
done

# What the browser and the sync server exchange also builds for the browser.
for forbidden in tokio sea-orm automerge slint flequit-query flequit-repository \
                 flequit-core flequit-platform flequit-sync flequit-infrastructure \
                 flequit-infrastructure-automerge flequit-infrastructure-sqlite; do
  check_no_dep flequit-web-api "$forbidden"
done

# The browser's storage is memory and requests to the server. Everything else that
# stores or signs has no wasm backend, or belongs to the server.
for forbidden in sea-orm automerge ureq reqwest slint flequit-ui flequit-sync \
                 flequit-infrastructure flequit-infrastructure-automerge \
                 flequit-infrastructure-sqlite flequit-infrastructure-remote; do
  check_no_dep flequit-infrastructure-web "$forbidden"
done

# The platform crate is a leaf: it must not pull in domain or storage layers.
for forbidden in flequit-model flequit-query flequit-repository flequit-core flequit-infrastructure; do
  check_no_dep flequit-platform "$forbidden"
done

# The sync server shares the documents, their signatures and the item format with the app, and
# nothing else: no UI, no app-side domain logic or storage. The app in turn never
# links the server.
for forbidden in slint flequit-ui flequit-core flequit-infrastructure \
                 flequit-infrastructure-automerge flequit-infrastructure-sqlite flequit-repository \
                 flequit-settings flequit-platform; do
  check_no_dep flequit-sync "$forbidden"
  check_no_dep flequit-server "$forbidden"
done
check_no_dep flequit-sync flequit-server
# The app's client of the server only moves what flequit-sync defines.
for forbidden in slint flequit-ui flequit-core flequit-infrastructure \
                 flequit-infrastructure-sqlite flequit-infrastructure-automerge \
                 flequit-repository; do
  check_no_dep flequit-infrastructure-remote "$forbidden"
done
check_no_dep flequit-core flequit-infrastructure-remote
check_no_dep flequit-ui flequit-infrastructure-remote
check_no_dep flequit-core flequit-infrastructure-web
check_no_dep flequit-ui flequit-infrastructure-web
check_no_dep flequit-app flequit-infrastructure-web
for crate in flequit-core flequit-infrastructure flequit-infrastructure-automerge \
             flequit-infrastructure-remote flequit-infrastructure-web \
             flequit-ui flequit-app; do
  check_no_dep "$crate" flequit-server
done

# What the app and the sync server share depends on nothing that only one of them
# uses, and the server depends on nothing else of ours.
for manifest in crates/shared/*/Cargo.toml crates/server/*/Cargo.toml; do
  outside=""
  for dep in $(sed -nE 's/^(flequit-[a-z-]+)[ .].*/\1/p' "$manifest"); do
    [[ -d "crates/shared/$dep" ]] || outside+=" $dep"
  done
  if [[ -n "$outside" ]]; then
    fail "$manifest may only depend on crates under crates/shared/:$outside"
  else
    pass "$(basename "$(dirname "$manifest")") depends on shared crates only"
  fi
done

# --- 2. Platform cfg isolation --------------------------------------------
#
# Conditional compilation on the target OS/arch belongs only to
# flequit-platform/src/platform/. Anywhere else it makes the buildable
# combinations impossible to reason about.

cfg_hits="$(grep -rnE '#\[cfg(_attr)?\([^)]*target_(os|arch|family|vendor)' \
  --include='*.rs' crates/ \
  | grep -v '^crates/client/flequit-platform/src/platform/' \
  | grep -vE ':[[:space:]]*//' \
  || true)"

if [[ -n "$cfg_hits" ]]; then
  fail "platform cfg outside crates/client/flequit-platform/src/platform/:"
  echo "$cfg_hits" >&2
else
  pass "platform cfg is confined to flequit-platform/src/platform/"
fi

# --- 3. Hardcoded home-relative paths -------------------------------------
#
# All filesystem access starts from flequit_platform::paths, because mobile
# sandboxes are not predictable at compile time.

path_hits="$(grep -rnE '"(~|/home/|/Users/|C:\\\\Users)' \
  --include='*.rs' crates/ \
  | grep -v '^crates/client/flequit-platform/' \
  | grep -v '/tests/' \
  || true)"

if [[ -n "$path_hits" ]]; then
  fail "hardcoded user paths found (use flequit_platform::paths):"
  echo "$path_hits" >&2
else
  pass "no hardcoded user paths outside flequit-platform"
fi

# --- 4. No Tokio runtime above the platform -------------------------------
#
# A browser has no Tokio runtime and no Tokio timers. The UI and the domain layer
# run background work and wait through flequit_platform::runtime. Channels and
# locks (tokio::sync) work everywhere. Tests may use Tokio.

runtime_hits="$(find crates/client/flequit-ui/src crates/client/flequit-core/src -name '*.rs' -exec awk '
    FNR == 1 { is_test = 0 }
    /^#\[cfg\(test\)\]/ { is_test = 1 }
    !is_test && !/^[[:space:]]*\/\// \
      && /tokio::(runtime|time|task|spawn|fs|net|io|process|signal)/ \
      { print FILENAME ":" FNR ": " $0 }
  ' {} +)"

if [[ -n "$runtime_hits" ]]; then
  fail "Tokio runtime used directly (use flequit_platform::runtime):"
  echo "$runtime_hits" >&2
else
  pass "flequit-ui and flequit-core leave the Tokio runtime to flequit-platform"
fi

# --- 5. One dependency tree -------------------------------------------------
#
# Cargo unifies features over the crates it is asked to build. When a crate the
# app does not use (the sync server, say) turns on a feature of a shared
# dependency, `cargo run -p flequit-app` and `cargo test --workspace` each build
# their own copy of it and of everything above it: minutes and gigabytes.

resolved() {
  cargo tree --locked "$@" --prefix none -f '{p} {f}' | sed 's/ (\*)$//' | sort -u
}

app_tree="$(resolved -p flequit-app -e normal,build)"
workspace_tree="$(resolved --workspace -e normal,build,dev)"
extra="$(comm -23 <(echo "$app_tree") <(echo "$workspace_tree"))"

if [[ -n "$extra" ]]; then
  fail "built with other features by \`cargo test --workspace\` than for the app:"
  echo "$extra" >&2
else
  pass "the app and the workspace share one dependency tree"
fi

# --- Result ----------------------------------------------------------------

echo
if [[ $failures -gt 0 ]]; then
  echo "$failures architectural check(s) failed." >&2
  exit 1
fi
echo "All architectural checks passed."
