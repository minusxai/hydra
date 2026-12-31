FROM node:22.23.4-bookworm-slim
RUN npm install -g @earendil-works/pi-coding-agent@1.10.0 && pi --version
USER node
WORKDIR /work
