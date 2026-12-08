# SPDX-License-Identifier: Apache-2.0
FROM node:22-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates chromium-headless-shell fonts-liberation libnss3-tools \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /smoke
RUN npm install --ignore-scripts --no-save playwright@1.57.0
ENV SMOKE_CHROMIUM=/usr/bin/chromium-headless-shell
COPY captures.mjs fixtures.mjs smoke.mjs ./
COPY browser.sh ./
CMD ["bash", "/smoke/browser.sh"]
