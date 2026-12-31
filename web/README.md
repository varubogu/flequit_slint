# Flequit in the browser

The same screens as the app, with everything kept on the sync server. The
browser itself stores nothing. How it works and why:
`docs/ja/develop/design/data/web-app.md`.

The JavaScript here logs in (`login.js`), waits for the approval of the browser
or starts without the app (`recovery.js` has what takes the recovery key), and
shows what there is to say before and over the canvas (`messages.js`, English
and Japanese).
Everything else is `crates/client/flequit-web`.

## Prerequisites

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli
```

## Build

```sh
cargo build --release -p flequit-web --target wasm32-unknown-unknown --features wasm
wasm-bindgen --target web --no-typescript \
  --out-dir web/pkg \
  target/wasm32-unknown-unknown/release/flequit_web.wasm
./scripts/build-web-font.py   # needs npm and `pip install fonttools`
```

The last step makes `web/pkg/japanese.ttf`. Slint's browser build only has a
Latin font and cannot use the ones of the device, so the page loads this one.

The `wasm` feature adds the `wasm-bindgen` entry point. It stays off for host
builds so that `cargo build --workspace` resolves the same dependency features
as `cargo run -p flequit-app` and `target/` holds one copy of each crate.

## Run

```sh
cargo run -p flequit-sync-tests --example web_preview
# then open http://localhost:8080/app/
```

This starts a real server with one person and one project, and serves the page
from it. It prints what to log in with, and approves each new browser by itself.
With `-- --wait` it does not, and prints the recovery key to approve one with.
Making a new account shows how somebody starts without the app; that takes a
passkey.
The password is fixed and anybody can register, so it only listens on this computer. Its data is gone when
it stops, and changed files are only served after starting it again.

A real server serves this folder when its setting `web` names it
(`docs/ja/develop/commands.md`).

## Checking it without a wasm toolchain

`flequit-web` builds for the host as well, so `cargo test -j 4 -p flequit-web`
runs the page headless against a server that is only pretended.

## Not implemented

- Notifications and the file picker. `WebPlatform` does not report the
  capabilities, so the UI hides those affordances.
- Settings are not kept: they last until the page is closed.
