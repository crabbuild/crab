ARG BASE
FROM ${BASE}
ADD --chown=65534:65534 target.tar /tmp/job/
RUN test -d /tmp/job/target/debug/deps && test ! -e /tmp/job/.cargo/config.toml \
    && printf '[build]\ntarget-dir = "/tmp/job/target"\njobs = 1\n[profile.dev]\nincremental = false\ndebug = 0\n' > /tmp/job/.cargo/config.toml
