# cloacina-compiler — polling build worker.
#
# The image published as ghcr.io/colliery-io/cloacina-compiler at each release
# (CLOACINA-T-1088). It needs the Rust toolchain at runtime: the compiler
# shells out to `cargo build` per uploaded package. It carries no cloacina
# source: packages resolve the cloacina crates from the registry (or from the
# operator's vendor dir). Pair with the server via docker-compose. See
# CLOACI-I-0097 + ADR-0004 for the two-binary rationale.
#
# docker/Dockerfile.compiler is the dev/e2e image: it bakes the workspace for
# `--dev-workspace` and is not published.
#
# Build:  docker build -f deploy/docker/compiler.Dockerfile -t cloacina-compiler .
# Run:    docker run -e DATABASE_URL=postgres://... cloacina-compiler

ARG RUST_VERSION=1.100.0
# CLOACINA-T-1188: the compiler vendors the dependencies of a Python package
# with uv (CLOACINA-T-1073). The same version as docker/Dockerfile.compiler;
# a test of cloacina-server checks that the two agree.
ARG UV_VERSION=0.9.21
# CLOACINA-T-1374: the stage (or the image) with the compiled third-party
# crates. See "The dependency layer" below.
ARG DEPS_IMAGE=deps
# CLOACINA-T-1411: sccache, for the build cache `sccache`
# (CLOACINA_TENANT_COMPILER_CACHE=sccache). One release, checked by its
# SHA-256 (the .sha256 files of the release). The same values as in the other
# compiler image; a test of cloacina-server checks that the two agree.
ARG SCCACHE_VERSION=0.20.1
ARG SCCACHE_SHA256_AMD64=c9f6c5a3ae84d9da0956b28c357a365827bda33f3383647fc0b67484c74a5ea9
ARG SCCACHE_SHA256_ARM64=505324daad5fcbb1a3cab5d57d26ef42baf4d10b236df7de93a008196f1f2230

FROM ghcr.io/astral-sh/uv:${UV_VERSION} AS uv

# CLOACINA-T-1411: the static (musl) sccache binary of the release.
FROM rust:${RUST_VERSION}-bookworm AS sccache
ARG SCCACHE_VERSION
ARG SCCACHE_SHA256_AMD64
ARG SCCACHE_SHA256_ARM64
ARG TARGETARCH
RUN set -eu; \
    case "${TARGETARCH:-$(dpkg --print-architecture)}" in \
        amd64) arch=x86_64; sum="${SCCACHE_SHA256_AMD64}" ;; \
        arm64) arch=aarch64; sum="${SCCACHE_SHA256_ARM64}" ;; \
        *) echo "no sccache release for this architecture" >&2; exit 1 ;; \
    esac; \
    name="sccache-v${SCCACHE_VERSION}-${arch}-unknown-linux-musl"; \
    curl -fsSL --retry 5 --retry-all-errors --retry-connrefused -o /tmp/sccache.tar.gz \
        "https://github.com/mozilla/sccache/releases/download/v${SCCACHE_VERSION}/${name}.tar.gz"; \
    echo "${sum}  /tmp/sccache.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/sccache.tar.gz -C /tmp; \
    install -m 0755 "/tmp/${name}/sccache" /usr/local/bin/sccache; \
    /usr/local/bin/sccache --version

# ---------------------------------------------------------------------------
# Stage 1: Build
# ---------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-bookworm AS toolchain

# Same build chain as the cloacina-server builder stage.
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

WORKDIR /app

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
# In CI the layer is a prebuilt image (`compiler-deps` in ci/images/tags.sh): the
# build gets it with `--build-arg DEPS_IMAGE=<image>`. With no argument the
# build makes the stage here. The two give the same image.
FROM toolchain AS skeleton
COPY . /src
RUN python3 /src/ci/images/skeleton.py /src /skeleton

FROM toolchain AS deps
COPY --from=skeleton /skeleton /app
COPY ci/images/prune.sh /usr/local/bin/cloacina-prune
# The prune removes the output of the empty crates of this repository:
# cargo must compile them from the real source files in the next stage.
RUN cargo build --release --locked -p cloacina-compiler --bin cloacina-compiler \
 && bash /usr/local/bin/cloacina-prune /app/target /app

FROM ${DEPS_IMAGE} AS builder

# The real source files.
COPY . .
RUN cargo build --release --locked -p cloacina-compiler --bin cloacina-compiler

# ---------------------------------------------------------------------------
# Stage 2: Runtime — full rust image so `cargo build` works on uploaded packages
# ---------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-bookworm

# The build chain is here at runtime too: uploaded packages compile against
# libpq / pyo3 / rdkafka, the same libraries the server and agent images
# carry for the cdylibs they load. CLOACINA-T-1484: git and openssh-client
# fetch a git dependency over HTTPS or SSH with the tenant's package sources.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        cmake \
        libpq-dev \
        libsasl2-dev \
        libssl-dev \
        pkg-config \
        git \
        openssh-client \
        ca-certificates \
        python3 \
        python3-dev \
    && rm -rf /var/lib/apt/lists/*

# uv installs the wheels that a Python package's lock file names. It needs
# the python3 above and runs no code of a wheel.
COPY --from=uv /uv /usr/local/bin/uv

# CLOACI-T-0836: constructor providers are built to WASM components at package
# build time (`cargo build --target wasm32-wasip2`, or wasm32-wasip3 for a
# provider with `wasm-target = "wasm32-wasip3"`, CLOACINA-T-1305).
RUN rustup target add wasm32-wasip2 wasm32-wasip3

# CLOACINA-T-1411: sccache. A build uses it only with the build cache
# `sccache` (`--sccache`).
COPY --from=sccache /usr/local/bin/sccache /usr/local/bin/sccache
RUN sccache --version

COPY --from=builder /app/target/release/cloacina-compiler /usr/local/bin/

RUN mkdir -p /var/lib/cloacina
ENV CLOACINA_HOME=/var/lib/cloacina

# Local status/health — cloacinactl compiler status talks to this.
EXPOSE 9000

LABEL org.opencontainers.image.source="https://github.com/colliery-io/cloacina"
LABEL org.opencontainers.image.description="cloacina-compiler — build service for uploaded workflow packages"
LABEL org.opencontainers.image.licenses="Apache-2.0"

ENTRYPOINT ["cloacina-compiler"]
CMD ["--bind", "0.0.0.0:9000"]
