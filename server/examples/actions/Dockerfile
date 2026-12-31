FROM alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc AS fence
RUN apk add --no-cache nftables

FROM debian:bookworm-slim@sha256:88200866dfff7ea7f5cbcb6ec7c8a701889efe6fe859fe64d6990e4b07ea4171 AS runner
RUN apt-get update && apt-get install -y --no-install-recommends git util-linux \
    && rm -rf /var/lib/apt/lists/* && mkdir /probe && chown 65534:65534 /probe
WORKDIR /probe
COPY --chown=65534:65534 install_inputs.sh archives.sha256 *.tar.gz ./
USER 65534:65534
# Keep the job workspace inside the size-limited gVisor overlay.
RUN sh install_inputs.sh && mkdir /tmp/job
WORKDIR /tmp/job
CMD ["/bin/sleep", "300"]
