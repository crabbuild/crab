FROM crab-runsc-probe
USER 0:0
COPY own-tool /opt/own/bin/own-tool
ENV OWN_HOME=/opt/own PATH=/opt/own/bin:$PATH
USER 65534:65534
