# Self-hosted alternative to the Cloudflare Worker: signaling server + phone page.
# Build from the monorepo root:
#   docker build -f system/server-selfhost/deploy/Dockerfile -t lensbridge-server .
FROM rust:1-slim AS build
WORKDIR /src
COPY system/ .
RUN cargo build --release -p lensbridge-server

FROM debian:stable-slim
RUN useradd --system --no-create-home lensbridge
COPY --from=build /src/target/release/lensbridge-server /usr/local/bin/lensbridge-server
COPY iphone-web/public /srv/lensbridge/web
# same origin: the page talks to this server's /ws
RUN sed -i "s|^export const SIGNAL_URL = .*|export const SIGNAL_URL = '';|" /srv/lensbridge/web/js/config.js
USER lensbridge
ENV LB_LISTEN=0.0.0.0:8080 LB_WEB_DIR=/srv/lensbridge/web LB_TRUST_PROXY=true
EXPOSE 8080
CMD ["lensbridge-server"]
