ARG RUST_VERSION=1.91.0

# The Rust build runs on the build machine's own CPU and cross-compiles for the
# target's. It used to run *as* the target platform, which on an amd64
# workstation meant compiling the arm64 image inside QEMU: every rustc
# instruction translated, about 6x slower, two to three hours a release. Now
# only the small runtime stage below runs as the target platform.
#
# For a cross build (TARGETARCH != BUILDARCH) this installs the target's C
# toolchain and its OpenSSL from Debian's multiarch archive; crates that build
# C (ring, LMDB, jemalloc, openssl-sys) find them through the variables in
# /cross-env.sh. A native build gets the plain toolchain and the same
# explicit --target, so both land in target/<triple>/release.
FROM --platform=$BUILDPLATFORM rust:${RUST_VERSION}-slim-bookworm AS rust-builder
ARG TARGETARCH
ARG BUILDARCH

RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) triple=x86_64-unknown-linux-gnu; gnu=x86_64-linux-gnu; pkg=x86-64-linux-gnu ;; \
      arm64) triple=aarch64-unknown-linux-gnu; gnu=aarch64-linux-gnu; pkg=aarch64-linux-gnu ;; \
      *) echo "unsupported TARGETARCH $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    env_name="$(echo "$triple" | tr 'a-z-' 'A-Z_')"; \
    cc_name="$(echo "$triple" | tr '-' '_')"; \
    echo "export CARGO_BUILD_TARGET=$triple" > /cross-env.sh; \
    if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
      dpkg --add-architecture "$TARGETARCH"; \
      apt-get update; \
      apt-get install -y pkg-config make "gcc-$pkg" "g++-$pkg" "libc6-dev-$TARGETARCH-cross" "libssl-dev:$TARGETARCH"; \
      { \
        echo "export CARGO_TARGET_${env_name}_LINKER=$gnu-gcc"; \
        echo "export CC_${cc_name}=$gnu-gcc"; \
        echo "export CXX_${cc_name}=$gnu-g++"; \
        echo "export AR_${cc_name}=$gnu-ar"; \
        echo "export PKG_CONFIG_ALLOW_CROSS=1"; \
        echo "export PKG_CONFIG_PATH=/usr/lib/$gnu/pkgconfig"; \
      } >> /cross-env.sh; \
    else \
      apt-get update; \
      apt-get install -y pkg-config libssl-dev make; \
    fi; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add "$triple"

WORKDIR /usr/src/app

# Copy the project for building
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
# Stamps the binary with the commit it was built from. Cargo picks this up by
# name, so omitting it does not fail the copy -- it just silently builds an
# unstamped relay.
COPY build.rs ./
COPY src ./src
COPY benches ./benches

# Build all binaries (console feature disabled for stability testing)
# tokio_unstable needed for runtime metrics used by watchdog
# tokio_taskdump enables task dumps when deadlocks are detected (Linux only)
ENV RUSTFLAGS="--cfg tokio_unstable --cfg tokio_taskdump"

# Parallelism cap for constrained build hosts. Limiting the builder's CPU alone
# is not enough: cargo still spawns one rustc per core, which thrashes against
# the cgroup quota and multiplies peak memory. Set CARGO_BUILD_JOBS=1 when
# building on a box that is also serving traffic.
#
# The default is the literal "default" — cargo's own word for "use all cores" —
# and not an empty value. `ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}` with the
# arg unset does not leave the variable unset, it sets it to "", and cargo then
# tries to parse "" as a job count and aborts:
#
#   error: could not parse ``. Number of parallel jobs should be `default` or a number.
#
# Every build that did not pass the arg therefore failed at exit 101, which is
# why CI could not build this image at all.
ARG CARGO_BUILD_JOBS=default
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}

# Stamp the build so the admin console can say what it is running. The .git
# directory is not in the build context, so build.rs cannot work this out for
# itself here -- pass it in:
#   docker compose build --build-arg GIT_SHA=$(git rev-parse --short HEAD) \
#                        --build-arg BUILD_TIME=$(date -u +%Y-%m-%dT%H:%M:%SZ)
# Left empty, build.rs falls back to git and then to "unknown".
ARG GIT_SHA=
ARG BUILD_TIME=
ENV GIT_SHA=${GIT_SHA}
ENV BUILD_TIME=${BUILD_TIME}

FROM rust-builder AS relay-binary
RUN . /cross-env.sh \
    && cargo build --locked --release --bin groups_relay \
    && mkdir -p /out \
    && cp "target/$CARGO_BUILD_TARGET/release/groups_relay" /out/

# For relay-only updates with unchanged console, storage tools and runtime.
# Keep the base immutable. No target-platform RUN (or binfmt) is required.
FROM ghcr.io/obelisk-app/obelisk-relay@sha256:7107218e40370ccbabc3a9c6ff5175ff7062c528310ec4d76c81be0dfb67af0d AS relay-update
COPY --from=relay-binary /out/groups_relay /app/groups_relay

FROM rust-builder AS all-binaries
RUN . /cross-env.sh \
    && cargo build --locked --release --bins \
    && mkdir -p /out \
    && cd "target/$CARGO_BUILD_TARGET/release" \
    && cp groups_relay delete_event add_original_relay lmdb_stat /out/

# Install binaries from relay_builder.
#
# Pinned to the same commit Cargo.lock names for the relay itself. Unpinned, this
# resolved to whatever upstream HEAD happened to be at build time -- which is
# already a different commit from the one the relay is built against, so these
# tools were being compiled against a newer storage layer than the database they
# operate on. For export_import, nostr-lmdb-dump and nostr-lmdb-integrity, all of
# which read and rewrite the live LMDB, that mismatch is the kind that corrupts
# rather than the kind that fails loudly.
#
# Keep this in step with the `relay_builder` entry in Cargo.lock. `--locked` makes
# the build fail rather than silently resolve a different dependency graph.
ARG RELAY_BUILDER_REV=0c9c93a91eff45365a1f9908ca95fa1f0b5a13af
RUN . /cross-env.sh && cargo install --git https://github.com/verse-pbc/relay_builder \
    --target "$CARGO_BUILD_TARGET" \
    --root /out-tools \
    --rev ${RELAY_BUILDER_REV} \
    --locked \
    --bin export_import \
    --bin negentropy_sync \
    --bin nostr-lmdb-dump \
    --bin nostr-lmdb-integrity

# The console is plain HTML/JS/CSS, the same on every CPU: built natively.
FROM --platform=$BUILDPLATFORM node:24-slim AS frontend-builder

WORKDIR /usr/src/app/frontend

RUN apt-get update && apt-get install -y \
    python3 \
    make \
    g++ \
    && rm -rf /var/lib/apt/lists/*

COPY frontend/package*.json ./
COPY frontend/pnpm-lock.yaml ./
COPY frontend/vendor/ ./vendor/

RUN npm install -g pnpm@9.15.9 && pnpm install --frozen-lockfile

COPY frontend/src ./src
COPY frontend/public ./public
COPY frontend/index.html ./
COPY frontend/vite.config.mts ./
COPY frontend/tsconfig.json ./
COPY frontend/postcss.config.cjs ./
COPY frontend/tailwind.config.js ./

ENV NODE_ENV=production
RUN pnpm run build

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y \
    libssl-dev \
    curl \
    iproute2 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy all pre-built binaries and default config
COPY --from=all-binaries /out/groups_relay ./groups_relay
COPY --from=all-binaries /out/delete_event ./delete_event
COPY --from=all-binaries /out/add_original_relay ./add_original_relay
# The admin console shells out to this to measure free-list slack: LMDB forbids
# opening the same environment twice in one process, so the running relay cannot
# measure the database it is serving from.
COPY --from=all-binaries /out/lmdb_stat ./lmdb_stat
# console_dump requires console-dump feature, skipped for stability testing
# COPY --from=rust-builder /usr/src/app/target/release/console_dump ./console_dump
# Copy cargo-installed binaries
COPY --from=all-binaries /out-tools/bin/export_import ./export_import
COPY --from=all-binaries /out-tools/bin/negentropy_sync ./negentropy_sync
COPY --from=all-binaries /out-tools/bin/nostr-lmdb-dump ./nostr-lmdb-dump
COPY --from=all-binaries /out-tools/bin/nostr-lmdb-integrity ./nostr-lmdb-integrity
COPY config/settings.yml ./config/
COPY --from=frontend-builder /usr/src/app/frontend/dist ./frontend/dist

EXPOSE 8080
EXPOSE 6669

ENV NODE_ENV=production

CMD ["./groups_relay"]
