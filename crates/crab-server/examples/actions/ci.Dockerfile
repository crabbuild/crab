FROM ubuntu:24.04@sha256:2cdbdced2e493da98397988c0b9d4da21e8d4e4294a9bda51ee17d2df95e246a AS system
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    bash ca-certificates curl git openssl python3 time unzip util-linux xz-utils \
    build-essential cmake pkg-config libfuse3-dev libssl-dev lld protobuf-compiler shellcheck \
    fonts-liberation fonts-noto-color-emoji fonts-wqy-zenhei libasound2t64 libatk-bridge2.0-0t64 \
    libatk1.0-0t64 libatspi2.0-0t64 libcairo2 libcups2t64 libdbus-1-3 libdrm2 libgbm1 \
    libglib2.0-0t64 libnspr4 libnss3 libpango-1.0-0 libx11-6 libxcb1 libxcomposite1 \
    libxdamage1 libxext6 libxfixes3 libxkbcommon0 libxrandr2 \
    && rm -rf /var/lib/apt/lists/* && install -d -o 65534 -g 65534 /tmp/job /probe

FROM system AS runner
# Bind archives during installation. The signed layers contain the installed
# files only, leaving room for the dependency caches in the offline bundle.
RUN --network=none --mount=type=bind,source=downloads,target=/inputs \
    set -eu; cd /inputs; sha256sum --strict -c checksums; \
    for file in *.tar.xz; do \
        tar -xJf "$file" -C /tmp; \
        "/tmp/${file%.tar.xz}/install.sh" --prefix=/usr/local --disable-ldconfig; \
        rm -rf "/tmp/${file%.tar.xz}"; \
    done; \
    tar -xzf actionlint_*.tar.gz -C /usr/local/bin actionlint; \
    mkdir -p /opt/browsers; \
    unzip -q chrome-headless-shell-linux64.zip -d /opt/browsers/chromium_headless_shell-1234; \
    unzip -q ffmpeg-linux.zip -d /opt/browsers/ffmpeg-1011

USER 65534:65534
WORKDIR /probe
RUN --network=none --mount=type=bind,source=actions,target=/archives \
    cp /archives/* . && sh install_inputs.sh && rm *.tar.gz
WORKDIR /tmp/job
ENV PATH="/probe/cache/tool_cache/node/22.24.0/x64/bin:${PATH}" \
    PLAYWRIGHT_BROWSERS_PATH=/opt/browsers CARGO_HOME=/opt/ci/cargo \
    CARGO_NET_OFFLINE=true npm_config_cache=/opt/ci/npm npm_config_offline=true
COPY --chown=65534:65534 seed/ /opt/ci/
CMD ["/bin/sleep", "300"]
