# Build from a private staging directory containing only approved dependency
# inputs. No checkout, host settings, registry credentials or build outputs.
ARG BASE
FROM ${BASE}
COPY node/bin/node /usr/local/bin/node
COPY node/lib/node_modules/npm/ /usr/local/lib/node_modules/npm/
# The guest clears the image environment and starts from a fresh HOME.
RUN ln -s /usr/local/lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && for tool in rustc cargo rustdoc; do ln -s "$(rustup which "$tool")" "/usr/local/bin/$tool" || exit 1; done
# Crab's Cargo config names the cross linker even for a native ARM64 build.
RUN if [ "$(uname -m)" = aarch64 ]; then ln -s /usr/bin/cc /usr/local/bin/aarch64-unknown-linux-gnu-gcc; fi
COPY --chown=65534:65534 npm/_cacache/ /opt/npm/_cacache/
COPY --chown=65534:65534 cargo/registry/cache/ /opt/cargo/registry/cache/
COPY --chown=65534:65534 cargo/registry/index/ /opt/cargo/registry/index/
COPY --chown=65534:65534 cargo/git/db/ /opt/cargo/git/db/
RUN chown 65534:65534 /opt/npm /opt/cargo /opt/cargo/registry /opt/cargo/git
USER 65534:65534
# run_command clears the image environment. Let ordinary npm and Cargo
# invocations find the same disposable caches as the qualification trial.
RUN mkdir /tmp/job && ln -s /opt/npm /tmp/job/.npm && ln -s /opt/cargo /tmp/job/.cargo \
    && test -x /usr/bin/git && test -x /usr/bin/python3 && test -x /usr/bin/prlimit
WORKDIR /tmp/job
ENTRYPOINT []
CMD ["/bin/sleep", "300"]
