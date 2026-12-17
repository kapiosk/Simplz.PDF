# Simplz.PDF, Rust edition. Same HTTP contract and the same Chromium build as
# the Python image, without Python or Node at runtime.

# --- compile (unit tests run here too, so a failing test fails the build) ---
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo test --release --locked \
    && cargo build --release --locked \
    && cp target/release/simplz-pdf /simplz-pdf

# --- browser -----------------------------------------------------------------
# Playwright is used only as a downloader here, pinned to the version the
# Python image runs so both render with the identical chrome-headless-shell.
# The registry sits behind Cloudflare's 100 MiB request cap, so the ~188 MiB
# binary and the rest of the install are staged as two trees and COPYed as
# two layers (see ../Dockerfile for the full story).
FROM python:slim AS browser
ARG PLAYWRIGHT_VERSION=1.66.0
ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright
RUN apt-get update \
    && apt-get install -y --no-install-recommends libatomic1 \
    && rm -rf /var/lib/apt/lists/* \
    && pip install --no-cache-dir "playwright==${PLAYWRIGHT_VERSION}" \
    && playwright install --only-shell chromium \
    && mkdir -p /stage-rest /stage-big \
    && cp -a /ms-playwright /stage-rest/ms-playwright \
    && cd /stage-rest/ms-playwright \
    && shell="$(find . -type f -name chrome-headless-shell -size +50M | head -1)" \
    && [ -n "$shell" ] \
    && mkdir -p "/stage-big/ms-playwright/$(dirname "$shell")" \
    && mv "$shell" "/stage-big/ms-playwright/$shell"

# --- runtime -----------------------------------------------------------------
FROM debian:trixie-slim

ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright \
    RUST_LOG=info

# Chromium's shared libraries (the list `playwright install-deps chromium`
# installs), then fonts, as two layers to stay under the 100 MiB cap. tini
# reaps Chromium's helper processes and forwards SIGTERM.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates tini \
        libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64 \
        libcairo2 libcups2t64 libdbus-1-3 libdrm2 libfontconfig1 libfreetype6 \
        libgbm1 libglib2.0-0t64 libnspr4 libnss3 libpango-1.0-0 libx11-6 \
        libxcb1 libxcomposite1 libxdamage1 libxext6 libxfixes3 libxkbcommon0 \
        libxrandr2 \
    && rm -rf /var/lib/apt/lists/*

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        fonts-freefont-ttf fonts-ipafont-gothic fonts-liberation \
        fonts-noto-color-emoji fonts-tlwg-loma-otf fonts-unifont \
        fonts-wqy-zenhei xfonts-scalable \
    && rm -rf /var/lib/apt/lists/*

COPY --from=browser /stage-rest/ms-playwright /ms-playwright
COPY --from=browser /stage-big/ms-playwright /ms-playwright
COPY --from=build /simplz-pdf /usr/local/bin/simplz-pdf

# Fails the build if the image cannot launch Chromium and print a PDF.
RUN ["/usr/local/bin/simplz-pdf", "--self-test"]

EXPOSE 5501

# The image has no curl, wget or Python; the binary checks itself.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/simplz-pdf", "--healthcheck"]

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/simplz-pdf"]
