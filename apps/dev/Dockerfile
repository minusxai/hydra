FROM node:22.23.4-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates openssh-client procps ripgrep && rm -rf /var/lib/apt/lists/*
RUN npm install -g t3@0.1.16 @openai/codex@0.178.0 && codex --version \
  && T3CODE_HOME=/opt/t3 t3 --version \
  && chown -R root:root /opt/t3 \
  && chmod -R a+rX /opt/t3 \
  && npm uninstall -g t3 \
  && ln -s /opt/t3/runtime/versions/0.1.16/t3 /usr/local/bin/t3
USER node
RUN /usr/local/bin/t3 --version
WORKDIR /work
