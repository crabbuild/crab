# syntax=docker/dockerfile:1

# Packages a published Linux CLI release archive. The build context holds
# crab-linux-amd64.tar.gz or crab-linux-arm64.tar.gz from that release. Those
# binaries are built on Ubuntu 24.04 and need its glibc.
FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09

ARG TARGETARCH

LABEL org.opencontainers.image.source="https://github.com/crabbuild/crab" \
    org.opencontainers.image.description="Crab CLI with git-remote-crab" \
    org.opencontainers.image.licenses="Apache-2.0"

# Take the base image's published security updates, which the release scan requires.
RUN apt-get update \
    && apt-get upgrade --yes \
    && apt-get install --yes --no-install-recommends ca-certificates fuse3 git git-lfs openssh-client \
    && rm -rf /var/lib/apt/lists/*

ADD --chown=0:0 crab-linux-${TARGETARCH}.tar.gz /usr/local/bin/

# Register the Git drivers for every repository, and trust the /work mount,
# which the host user usually owns rather than this container's root.
RUN ln -s crab /usr/local/bin/git-remote-crab \
    && git lfs install --system --skip-repo \
    && crab install --system --no-completions \
    && git config --system --add safe.directory /work

WORKDIR /work
ENTRYPOINT ["crab"]
CMD ["--help"]
