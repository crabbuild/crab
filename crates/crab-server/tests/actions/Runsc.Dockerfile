# Disposable test image. Use the verified probe.tar as the entire context.
ARG BASE
FROM ${BASE}
COPY engine.test /engine.test
USER 0
RUN mkdir /probe && chown 65534:65534 /probe
COPY --chown=65534:65534 install_inputs.sh archives.sha256 *.tar.gz /probe/
USER 65534:65534
WORKDIR /probe
RUN sh install_inputs.sh
# An empty /tmp gets a separate gVisor tmpfs outside the root overlay quota.
RUN mkdir /tmp/job
WORKDIR /tmp/job
# Crab starts its own idle command. An entrypoint would end every longer job.
ENTRYPOINT []
CMD ["/bin/sleep", "300"]
