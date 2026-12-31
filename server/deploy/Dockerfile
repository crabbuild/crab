# syntax=docker/dockerfile:1

FROM node:22.23.2-bookworm-slim@sha256:83f487e0a63425e5b4d146fb5e5be574bcbe1b7b843d3ebafdd95eaf7767a7e5 AS frontend

WORKDIR /build
COPY packages/ui/.npmrc packages/ui/package.json packages/ui/package-lock.json packages/ui/
RUN npm ci --prefix packages/ui
COPY packages/ui/index.html packages/ui/tsconfig.json packages/ui/vite.config.ts packages/ui/build-manifest.ts packages/ui/
COPY packages/web/crab.optimized.svg packages/web/crab.optimized.svg
COPY packages/ui/src/ packages/ui/src/
RUN npm run build --prefix packages/ui
COPY server/deploy/playground/build.cjs packages/ui/
RUN node packages/ui/build.cjs

FROM rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS builder

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY vendor/nfs3_server/ vendor/nfs3_server/
COPY crates/ crates/
COPY cli/ cli/
COPY server/ server/
COPY packages/desktop/agent/ packages/desktop/agent/
# Rust embeds the protocol adapter and lock even when execution is disabled.
COPY packages/agent-worker/worker.ts packages/agent-worker/package-lock.json packages/agent-worker/
COPY packages/ui/.npmrc packages/ui/package.json packages/ui/package-lock.json packages/ui/index.html packages/ui/tsconfig.json packages/ui/vite.config.ts packages/ui/build-manifest.ts packages/ui/
COPY packages/ui/src/ packages/ui/src/
COPY packages/web/crab.optimized.svg packages/web/crab.optimized.svg
COPY --from=frontend /build/packages/ui/dist/ packages/ui/dist/
ARG GIT_SHA=unknown
ARG CRAB_SERVER_VERSION
ARG TARGETARCH
# Separate compiler processes exceed small builders' memory when pipelined.
# Private caches preserve dependencies without sharing concurrent Cargo writers.
RUN --mount=type=cache,id=crab-server-registry,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,id=crab-server-rust-1.97-${TARGETARCH},target=/build/target,sharing=private \
    GIT_SHA="$GIT_SHA" cargo build --release --locked --jobs 1 -p crab-server --features provider-cdn \
    && install -D target/release/crab-server /out/crab-server

# Build the isolated decoder independently of the server dependency graph.
FROM rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS lance-worker

RUN apt-get update && apt-get install --yes --no-install-recommends protobuf-compiler libprotobuf-dev
WORKDIR /build/server/lance-reader
COPY server/lance-reader/ ./
COPY server/crates/sql-worker/src/policy.rs server/crates/sql-worker/src/sum.rs ../crates/sql-worker/src/
# BuildKit preserves checkout mtimes. A source change can predate a cached
# artifact, so refresh the binary crate when this layer runs.
ARG TARGETARCH
RUN --mount=type=cache,id=crab-server-registry,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,id=crab-lance-1.97-${TARGETARCH},target=/build/server/lance-reader/target,sharing=private \
    touch src/main.rs && cargo build --release --locked --jobs 1 \
    && install -D target/release/crab-lance-reader /out/crab-lance-reader

FROM caddy:2.11.9-builder-alpine@sha256:646fee578e680989ca5c7fd1ce6f1de574d19fd71ef2221810cc0510a9f40c86 AS proxy-builder

# Pin both the Go standard library and Caddy's upstream x/net security update.
RUN GOTOOLCHAIN=go1.27.5 xcaddy build fd83c543f05e457c00a92f38a7cddf6e72470dee --output /usr/bin/caddy

# Compose proxies build this target so they run the same patched binary.
FROM caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 AS proxy
# Alpine ships BusyBox and OpenSSL fixes before the Caddy base image is rebuilt.
RUN apk upgrade --no-cache busybox busybox-binsh libcrypto3 libssl3 ssl_client
COPY --from=proxy-builder /usr/bin/caddy /usr/bin/caddy

FROM debian:bookworm-slim@sha256:88200866dfff7ea7f5cbcb6ec7c8a701889efe6fe859fe64d6990e4b07ea4171

ARG GIT_SHA=unknown
LABEL org.opencontainers.image.revision="$GIT_SHA"

RUN apt-get update \
    && apt-get install --yes --only-upgrade \
        libc-bin libc6 login passwd \
        bsdutils libblkid1 libmount1 libsmartcols1 libuuid1 mount util-linux util-linux-extra \
    && apt-get install --yes --no-install-recommends \
        apt=2.6.2 \
        bsdutils \
        libapt-pkg6.0=2.6.2 \
        libblkid1 \
        libc-bin \
        libc6 \
        libmount1 \
        libsmartcols1 \
        libuuid1 \
        mount \
        util-linux \
        util-linux-extra \
        curl \
        git \
        git-lfs \
        jq \
        openssl \
        libpam-modules=1.5.2-6+deb12u3 \
        libpam-modules-bin=1.5.2-6+deb12u3 \
        libpam-runtime=1.5.2-6+deb12u3 \
        libpam0g=1.5.2-6+deb12u3 \
        libpcre2-8-0=10.42-1+deb12u2 \
        libzstd1=1.5.4+dfsg2-5+deb12u1 \
        zlib1g=1:1.2.13.dfsg-1+deb12u1 \
    && rm -rf /var/lib/apt/lists/* \
    && printf 'crab:x:10001:\n' >> /etc/group \
    && printf 'crab:x:10001:10001:Crab server:/var/lib/crab:/bin/false\n' >> /etc/passwd \
    && install -d -o 10001 -g 10001 /etc/crab /var/lib/crab /var/lib/crab/tmp /var/lib/crab/cells /var/lib/crab/server

COPY --from=builder /out/crab-server /usr/local/bin/crab-server
COPY --from=lance-worker /out/crab-lance-reader /usr/local/bin/crab-lance-reader
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=proxy /usr/bin/caddy /usr/local/bin/caddy
COPY --chmod=0644 server/deploy/compose.Caddyfile /etc/crab/container.Caddyfile
COPY --chmod=0644 server/deploy/demo.sh /etc/crab/demo.sh
COPY --from=frontend /build/samples/ /etc/crab/samples/
COPY server/deploy/playground/kit/ /etc/crab/samples/
COPY packages/ui/src/features/home/lagoon.svg /etc/crab/samples/
COPY --chmod=0755 server/deploy/entrypoint.sh /usr/local/bin/crab-server-entrypoint

ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    TMPDIR=/var/lib/crab/tmp \
    XDG_CONFIG_HOME=/var/lib/crab/tmp/caddy/config \
    XDG_DATA_HOME=/var/lib/crab/tmp/caddy/data
USER crab:crab
EXPOSE 8080 8788 8789
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=30s --timeout=12s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/crab-server", "--config", "/etc/crab/server.toml", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/crab-server-entrypoint"]
CMD []
