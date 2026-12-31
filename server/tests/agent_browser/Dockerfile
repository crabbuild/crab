# Build offline from the staged qualification inputs, never a repository checkout.
ARG BASE
FROM ${BASE}
COPY debs/*.deb /opt/debs/
RUN dpkg -i /opt/debs/*.deb && rm -r /opt/debs \
    && ln -s "$(rustup which rustc)" /usr/local/bin/rustc
COPY node /usr/local/bin/node
COPY chrome /opt/chrome
COPY playwright-core /opt/node_modules/playwright-core
COPY react.js render.cjs /opt/
USER 65534:65534
# Keep /tmp nonempty so the job uses the bounded root overlay.
RUN mkdir /tmp/job && rustc --version && node --version && /opt/chrome/headless_shell --version
WORKDIR /tmp/job
ENTRYPOINT []
CMD ["/bin/sleep", "300"]
