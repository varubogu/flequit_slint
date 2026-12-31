# syntax=docker/dockerfile:1
#
# The sync server with the web page, for the CPU it is built on:
#
#   docker build -f deploy/server/Dockerfile -t flequit-server .
#
# How to run it: docs/ja/develop/commands.md. Compiling the web page takes about
# 8 GB of memory, so the two builds run one after the other, not as two stages.

FROM rust:trixie AS build
WORKDIR /src
# The image brings rustup; the version comes from rust-toolchain.toml alone.
COPY rust-toolchain.toml ./
RUN rustup toolchain install && rustup target add wasm32-unknown-unknown
COPY Cargo.toml Cargo.lock ./
# It has to be exactly the version of the library.
RUN version="$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')" \
    && cargo install wasm-bindgen-cli --version "$version" --locked
COPY . .
# The caches make the next build shorter; they are not part of the image.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p flequit-web --target wasm32-unknown-unknown --features wasm \
    && wasm-bindgen --target web --no-typescript --out-dir web/pkg \
        target/wasm32-unknown-unknown/release/flequit_web.wasm
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p flequit-server --features postgres \
    && cp target/release/flequit-server /usr/local/bin/

FROM node:22-trixie-slim AS node

FROM python:3.13-trixie AS font
WORKDIR /src
# scripts/build-web-font.py fetches the fonts with npm.
COPY --from=node /usr/local/bin/node /usr/local/bin/
COPY --from=node /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && pip install --no-cache-dir fonttools==4.69.1
COPY scripts/build-web-font.py scripts/
COPY i18n i18n
COPY crates/client/flequit-ui/ui crates/client/flequit-ui/ui
RUN ./scripts/build-web-font.py

# Volumes take over the owner of the folder they are mounted on.
FROM debian:trixie-slim AS folders
RUN install -d -o 65532 -g 65532 -m 700 /new/data /new/keys

# No shell and no package manager; runs as user 65532.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=folders /new/ /
COPY --from=build /usr/local/bin/flequit-server /usr/local/bin/
COPY --from=build /src/web /usr/share/flequit/web
COPY --from=font /src/web/pkg/japanese.ttf /usr/share/flequit/web/pkg/
# flequit-server.toml is looked for here, also by `docker compose exec`.
WORKDIR /etc/flequit
EXPOSE 8080
ENTRYPOINT ["flequit-server"]
CMD ["serve"]
