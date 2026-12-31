# Disposable qualification only. Supply a locally approved Python and Git image.
ARG BASE
FROM ${BASE}
USER 65534:65534
# Keep /tmp on the bounded root overlay. gVisor can mount a separate
# tmpfs over an empty /tmp, outside the root quota.
RUN mkdir /tmp/job && test -x /usr/bin/python3 && test -x /usr/bin/git && test -x /usr/bin/prlimit
WORKDIR /tmp/job
ENTRYPOINT []
CMD ["/bin/sleep", "300"]
