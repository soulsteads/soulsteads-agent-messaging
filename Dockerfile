FROM docker.io/library/rust:1.100.0-trixie@sha256:223cc32ddca8f3ee90c436dbc94b6b5f052ea7f9653c5201e9612f08ad7d21b8 AS rust-deps
WORKDIR /src
ENV CARGO_BUILD_JOBS=2
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
# Compile the locked dependencies before importing any application source.
# Stub the explicit targets so Cargo can parse the real manifest. Build only
# the stub library, then remove the local crate's outputs before caching.
RUN mkdir -p src/bin tests/fixtures \
    && touch src/lib.rs src/main.rs src/bin/codex_acp.rs src/bin/opencode_acp.rs \
        src/bin/claude_acp.rs src/bin/pi_acp.rs tests/fixtures/acp.rs \
    && cargo build --release --locked --lib \
    && cargo clean --release --locked -p soulsteads-agent-messaging \
    && rm -r src tests

FROM rust-deps AS build
COPY src/ src/
COPY assets/ assets/
COPY docs/PRIVATE-WORKSPACE.md docs/
COPY tests/fixtures/acp.rs tests/fixtures/acp.rs
RUN cargo build --release --locked --bin soulsteads-messaging

FROM docker.io/library/debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2 AS base
LABEL org.opencontainers.image.source="https://github.com/soulsteads/soulsteads-agent-messaging"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git libssl3t64 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 app \
    && useradd --uid 10001 --gid 10001 --home-dir /data/home --no-create-home app \
    && install -d -m 0700 -o 10001 -g 10001 /data /data/home /data/sessions /data/workspace
COPY LICENSE NOTICE /usr/share/doc/soulsteads-agent-messaging/
COPY --from=build /src/target/release/soulsteads-messaging /usr/local/bin/soulsteads-messaging
ENV HOME=/data/home SESSION_BASE_DIR=/data/sessions
USER 10001:10001
WORKDIR /data
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/soulsteads-messaging"]
CMD ["--help"]

# Optional native-agent variant. The final default target remains the small base.
FROM docker.io/library/node:24.24.0-trixie-slim@sha256:dba4ec110a0d6a2f5c030319586a231e634325e344b80577e25f9cbf303aa6f7 AS harness-deps
ARG TARGETARCH
ARG OPENCODE_VERSION=1.19.6
ARG PI_VERSION=1.10.0
ARG CODEX_VERSION=0.157.1
WORKDIR /opt/harnesses
# Select the published glibc binary directly rather than running its installer.
RUN case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64) package=opencode-linux-x64-baseline ;; \
      arm64|aarch64) package=opencode-linux-arm64 ;; \
      *) echo "Unsupported harness architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && npm install --ignore-scripts --no-audit --no-fund --save-exact \
      "$package@$OPENCODE_VERSION" \
      "@earendil-works/pi-coding-agent@$PI_VERSION" \
      "@openai/codex@$CODEX_VERSION" \
    && ln -sf "../$package/bin/opencode" node_modules/.bin/opencode

FROM build AS harness-adapters
RUN cargo build --release --locked --bin opencode-acp-rust --bin pi-acp-rust --bin codex-acp-rust

FROM base AS harnesses
USER 0:0
COPY --from=harness-deps /usr/local/bin/node /usr/local/bin/node
COPY --from=harness-deps /opt/harnesses/ /opt/harnesses/
COPY --from=harness-adapters /src/target/release/opencode-acp-rust /src/target/release/pi-acp-rust /src/target/release/codex-acp-rust /usr/local/bin/
# install -d does not apply its owner/mode to implicit parent directories.
RUN install -d -m 0700 -o 10001 -g 10001 /data/home/.config /data/home/.local \
    /data/home/.local/share /data/home/.local/state /data/home/.cache
ENV PATH=/opt/harnesses/node_modules/.bin:$PATH \
    XDG_CONFIG_HOME=/data/home/.config XDG_DATA_HOME=/data/home/.local/share \
    XDG_STATE_HOME=/data/home/.local/state XDG_CACHE_HOME=/data/home/.cache
USER 10001:10001

# Optional fourth backend, pinned to the reviewed public v0.3.0 release assets.
# Download in a throwaway build stage. Never mix a mutable host install,
# credential, or unverified archive with the final runtime.
FROM docker.io/library/debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2 AS native-harness-release
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
# tag v0.3.0, source 83362bfecdc0f75c77616d772f115a5956c30812.
# These exact published asset digests were checked against SHA256SUMS and the downloaded files.
RUN set -eu; \
    case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64) arch=amd64; sha=aea0deb4513416cb966df64493e5c967e255cf2659fbc7a93290f01877214e6c ;; \
      arm64|aarch64) arch=arm64; sha=74cc87d0d18832a43b57e123b857b0f5ba45bcece649e8817ca03ab1a6958f62 ;; \
      *) echo "No pinned native Harness for this architecture" >&2; exit 1 ;; \
    esac; \
    archive="soulsteads-harness-0.3.0-linux-$arch.tar.gz"; \
    curl --fail --location --silent --show-error --retry 3 --proto '=https' --proto-redir '=https' \
      "https://github.com/soulsteads/soulsteads-agent-harness/releases/download/v0.3.0/$archive" \
      --output "/tmp/$archive"; \
    printf '%s  %s\n' "$sha" "/tmp/$archive" | sha256sum --strict --check; \
    install -d -m 0755 /opt/harness-release/bin /opt/harness-release/doc; \
    tar -xOzf "/tmp/$archive" -- soulsteads-harness > /opt/harness-release/bin/soulsteads-harness; \
    chmod 0755 /opt/harness-release/bin/soulsteads-harness; \
    for member in LICENSE NOTICE THIRD-PARTY-NOTICES THIRD-PARTY-NOTICES.sha256; do \
      tar -xOzf "/tmp/$archive" -- "$member" > "/opt/harness-release/doc/$member"; \
      test -s "/opt/harness-release/doc/$member"; \
      chmod 0644 "/opt/harness-release/doc/$member"; \
    done; \
    test "$(/opt/harness-release/bin/soulsteads-harness --version)" = "soulsteads-harness 0.3.0"; \
    rm "/tmp/$archive"

# Leave both existing variants unchanged. This explicit target adds the
# release-pinned Soulsteads Harness to Pi, OpenCode and Codex.
FROM harnesses AS harnesses-with-soulsteads
USER 0:0
COPY --from=native-harness-release /opt/harness-release/bin/soulsteads-harness /usr/local/bin/
COPY --from=native-harness-release /opt/harness-release/doc/ /usr/share/doc/soulsteads-harness/
USER 10001:10001

FROM base AS runtime
