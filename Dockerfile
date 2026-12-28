# SPDX-License-Identifier: AGPL-3.0-or-later
# The image of a server: `aktujo serve --config /etc/aktujo/server.toml`, with everything in the one program – the web app
# and the OCR models, too. image.yml builds it for each architecture on a machine of its own. How to run it:
# deploy/compose.yaml, docs/server.md. Images from outside are pinned by digest.

# The web app. Install scripts of dependencies do not run.
FROM docker.io/library/node:26.11.1-trixie-slim@sha256:193fe51b64e77981119c98c2002c9e32a70e2f006fb4d25068ce0558998917f0 AS web
RUN npm install --global --ignore-scripts --no-audit --no-fund pnpm@12.13.0
WORKDIR /src/web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
# Its texts are shared with the terminal's.
COPY crates/aktujo-i18n/locales /src/crates/aktujo-i18n/locales
COPY web/ ./
RUN pnpm build

# Perl configures OpenSSL (vendored, for SQLCipher).
FROM docker.io/library/rust:1.99.1-slim-trixie@sha256:f6c4a35d21dbb3c89d7a8d056c193e94fc09037f2b58dd858b09c39a47dd02d7 AS build
RUN apt-get update && apt-get install -y --no-install-recommends make perl && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
COPY --from=web /src/crates/aktujo-web/web crates/aktujo-web/web
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p aktujo && cp target/release/aktujo /aktujo
# Where a server keeps the originals – or everything, with accounts elsewhere – and, apart from them, its key: a new volume
# takes the owner of the folder it is mounted on.
RUN mkdir /data /key

# Debian's C library, the certificates of the authorities and a user without rights (65532), no shell. distroless publishes
# no version tags; the digest pins the image of 2026-10-23.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:83b9b50586253821cf63ffcec87d3d94265a093ad30da232039af962dd8f4edf
LABEL org.opencontainers.image.title="aktujo" \
      org.opencontainers.image.description="Your documents, kept safe – the server for many people" \
      org.opencontainers.image.source="https://github.com/aktujo/aktujo" \
      org.opencontainers.image.documentation="https://aktujo.dev/server.html" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"
COPY --from=build /aktujo /usr/local/bin/aktujo
COPY --from=build --chown=65532:65532 --chmod=700 /data /var/lib/aktujo
COPY --from=build --chown=65532:65532 --chmod=700 /key /var/lib/aktujo-key
# The licences of what others made and is in the program and its web app; the packages of the base bring their own
# (/usr/share/doc).
COPY LICENSE crates/aktujo/licenses.txt /usr/share/doc/aktujo/
COPY web/public/licenses.txt /usr/share/doc/aktujo/web-app-licenses.txt
USER 65532:65532
EXPOSE 8074
ENTRYPOINT ["/usr/local/bin/aktujo"]
CMD ["serve", "--config", "/etc/aktujo/server.toml"]
