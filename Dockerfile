# syntax=docker/dockerfile:1.7
#
# cloacina-server — production HTTP API image (CLOACI-I-0111 / T-0604)
#
# Multi-stage build:
#   Stage 1 (builder): rust:1.100-slim — compiles cloacina-server in release.
#   Stage 2 (runtime): debian:bookworm-slim — minimal Debian + libpq5.
#
# Why debian:bookworm-slim instead of distroless?
#   The cloacina crate links against libpq dynamically (diesel/postgres
#   feature). Distroless cc-debian12 lacks libpq, and copying libpq + its
#   transitive deps (libgssapi-krb5, libldap, libssl, libsasl2, ...) from
#   the builder layer is fragile across base-image updates. Bookworm-slim
#   is ~80MB and `apt install libpq5` lands in ~6MB — net image ~150MB
#   compressed. Switching to distroless is a future size optimisation.
#
# Build:   docker build -t cloacina-server:dev .
# Run:     docker run --rm -e DATABASE_URL=postgres://... cloacina-server:dev
# Verify:  docker run --rm cloacina-server:dev --version

ARG RUST_VERSION=1.100.0
# CLOACINA-T-1374: the stage (or the image) with the compiled third-party
# crates. See "The dependency layer" below.
ARG DEPS_IMAGE=deps

# ---------------------------------------------------------------------------
# Stage 1: builder
# ---------------------------------------------------------------------------
# CLOACI-I-0141 (T-0932): the UI is a Leptos CSR app — trunk builds it to
# static wasm/js/css; the Rust stage embeds the prebuilt dist. No node stage.
FROM rust:${RUST_VERSION}-slim-bookworm AS ui-builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add wasm32-unknown-unknown
ARG TRUNK_VERSION=v0.21.14
ARG TARGETARCH
RUN case "$TARGETARCH" in \
      arm64) T=aarch64-unknown-linux-gnu ;; \
      *) T=x86_64-unknown-linux-gnu ;; \
    esac \
 && curl -fsSL --retry 5 --retry-all-errors --retry-connrefused -o /tmp/trunk.tar.gz \
      "https://github.com/trunk-rs/trunk/releases/download/${TRUNK_VERSION}/trunk-${T}.tar.gz" \
 && tar -xzf /tmp/trunk.tar.gz -C /usr/local/bin trunk \
 && rm /tmp/trunk.tar.gz
WORKDIR /build
# The whole tree: ui/ path-depends on crates/cloacina-client, which inherits
# workspace fields from the root manifest.
COPY . /build
RUN cd ui && trunk build --release

FROM rust:${RUST_VERSION}-slim-bookworm AS toolchain

# Build deps:
#   libpq-dev    — diesel/postgres
#   pkg-config   — libpq discovery
#   git          — vendored deps that resolve git refs at build time
#   python3 + python3-dev — pyo3-build-config needs an interpreter +
#                  headers (cloacina pulls pyo3 via its default 'python'
#                  feature; Python support is a core capability).
#   cmake, c++ (build-essential), libsasl2-dev, libssl-dev — rdkafka-sys
#                  clones + compiles librdkafka from source. cloacina's
#                  `kafka` default feature pulls it, since the kafka
#                  stream accumulator (`#[stream_accumulator(type =
#                  "kafka", ...)]`) is a first-class accumulator type,
#                  not an opt-in extra.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
        build-essential \
        cmake \
        libpq-dev \
        libsasl2-dev \
        libssl-dev \
        pkg-config \
        git \
        ca-certificates \
        python3 \
        python3-dev \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# ---------------------------------------------------------------------------
# The dependency layer (CLOACINA-T-1374)
# ---------------------------------------------------------------------------
# The stage `skeleton` makes the skeleton of the workspace: each Cargo.toml,
# the Cargo.lock, and an empty source file for each target
# (ci/images/skeleton.py). The stage `deps` compiles the third-party crates
# from it. A change to a source file gives the same skeleton, so Docker uses
# the layer of `deps` again and the last stage compiles only the crates of
# this repository.
#
# In CI the layer is a prebuilt image (`server-deps` in ci/images/tags.sh): the
# build gets it with `--build-arg DEPS_IMAGE=<image>`. With no argument the
# build makes the stage here. The two give the same image.
FROM toolchain AS skeleton
COPY . /src
RUN python3 /src/ci/images/skeleton.py /src /skeleton

FROM toolchain AS deps
COPY --from=skeleton /skeleton /build
COPY ci/images/prune.sh /usr/local/bin/cloacina-prune
# The prune removes the output of the empty crates of this repository:
# cargo must compile them from the real source files in the next stage.
RUN cargo build --release --locked --features embedded-ui --bin cloacina-server \
 && bash /usr/local/bin/cloacina-prune /build/target /build

FROM ${DEPS_IMAGE} AS builder

# The real source files.
COPY . .

# Release build, locked to ensure reproducibility against the committed
# Cargo.lock. The server crate has its default feature (`postgres`) and
# `embedded-ui`. The server runs on PostgreSQL only: it refuses any other
# database URL at start. The build runs at the workspace root, so the
# `cloacina` library is compiled with the features of every workspace
# member, and its SQLite backend is in the binary, but the server does not
# use it. No crate has a `kafka` feature: event sources are in providers.
# CLOACI-I-0130: copy in the trunk-built UI, then compile with the embedded-ui
# feature — the released image serves engine + REST API + web control plane
# from ONE binary/origin, the UI at the root (no separate UI service, no CORS).
COPY --from=ui-builder /build/ui/dist ui/dist
ENV CLOACINA_EMBEDDED_UI_SKIP_NPM=1
# The step removes `target` when it has the binary: the layer of this step
# then holds the binary only. The nightly image job exports each layer of
# this build to the Actions cache.
RUN cargo build --release --locked --features embedded-ui --bin cloacina-server \
 && cp target/release/cloacina-server /usr/local/bin/cloacina-server \
 && rm -rf target

# ---------------------------------------------------------------------------
# Stage 2: runtime
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

# Runtime deps:
#   libpq5          — diesel/postgres
#   ca-certificates — HTTPS calls (compiler callbacks, signature checks)
#   libpython3.11   — pyo3 dynamically links libpython.
#   libsasl2-2, libssl3 — librdkafka (bundled by rdkafka-sys) dyn-links
#                   SSL + SASL for kafka producer/consumer auth. Without
#                   these, the binary loads but kafka connection setup
#                   fails at runtime with a libsasl2.so.* not-found.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
        libpq5 \
        ca-certificates \
        libpython3.11 \
        libsasl2-2 \
        libssl3 \
 && rm -rf /var/lib/apt/lists/*

# Non-root user (uid 10001 stays clear of host /etc/passwd).
RUN groupadd --system --gid 10001 cloacina \
 && useradd --system --uid 10001 --gid cloacina --create-home --home-dir /home/cloacina cloacina

COPY --from=builder /usr/local/bin/cloacina-server /usr/local/bin/cloacina-server
RUN chmod +x /usr/local/bin/cloacina-server

USER cloacina
WORKDIR /home/cloacina

# DATABASE_URL is required at runtime; bind/home/etc. all have sensible
# CLI defaults exposed via clap.
ENV CLOACINA_HOME=/home/cloacina/.cloacina

EXPOSE 8080

# Image labels — drives the GitHub package linkage and makes
# `docker inspect` carry the source/license/description fields.
LABEL org.opencontainers.image.source="https://github.com/colliery-io/cloacina"
LABEL org.opencontainers.image.description="cloacina-server — workflow orchestration HTTP API"
LABEL org.opencontainers.image.licenses="Apache-2.0"

# No HEALTHCHECK directive — distroless-style images can't reliably curl
# /v1/health. Orchestrators (Kubernetes via the Helm chart in T-0605,
# docker-compose via the user's own healthcheck stanza) own probes for
# this image.

ENTRYPOINT ["/usr/local/bin/cloacina-server"]
