# syntax=docker/dockerfile:1
# Cadence — multi-stage build: Rust sidecar → dashboard → bot → runtime image.
# Works on AMD64 and ARM64.

# ---------- Stage 1: build the Rust sidecar --------------------------------
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS sidecar-builder
ARG TARGETPLATFORM
# audiopus-sys vendors libopus via CMake; make that path deterministic.
ENV CMAKE_POLICY_VERSION_MINIMUM=3.5
# Cross-compile when the target differs from the build platform.
RUN apt-get update && apt-get install -y --no-install-recommends cmake && \
    case "$TARGETPLATFORM" in \
    linux/arm64) rustup target add aarch64-unknown-linux-gnu && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu && echo 'export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc' >> ~/.cargo/config ;; \
  esac
WORKDIR /build
COPY sidecar/Cargo.toml sidecar/Cargo.lock* ./sidecar/
WORKDIR /build/sidecar
# Cache the dependency build with a dummy main.
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release 2>/dev/null || true
COPY sidecar/src ./src
# COPY preserves host mtimes, which can be older than the dummy source above:
# touch everything so cargo rebuilds the real crate instead of keeping the stub.
RUN find src -type f -exec touch {} + \
    && cargo build --release && cp target/release/cadence-ts3 /cadence-ts3

# ---------- Stage 2: build the dashboard SPA --------------------------------
FROM node:24-bookworm-slim AS dashboard-builder
WORKDIR /repo
COPY package.json package.json
COPY packages/shared/package.json packages/shared/
COPY packages/core/package.json packages/core/
COPY packages/ts3/package.json packages/ts3/
COPY packages/media/package.json packages/media/
COPY packages/playback/package.json packages/playback/
COPY packages/server/package.json packages/server/
COPY apps/bot/package.json apps/bot/
COPY apps/dashboard/package.json apps/dashboard/
RUN npm install --no-audit --no-fund
COPY packages packages
COPY apps apps
COPY tsconfig.base.json vitest.config.ts ./
RUN npm run build -w apps/dashboard

# ---------- Stage 3: bundle the bot ----------------------------------------
FROM node:24-bookworm-slim AS bot-builder
WORKDIR /repo
COPY --from=dashboard-builder /repo/package.json ./package.json
COPY --from=dashboard-builder /repo/node_modules ./node_modules
COPY --from=dashboard-builder /repo/packages ./packages
COPY --from=dashboard-builder /repo/apps ./apps
COPY tsconfig.base.json ./
RUN cd apps/bot && node build.mjs

# ---------- Stage 4: runtime --------------------------------------------------
FROM node:24-bookworm-slim AS runtime
ENV NODE_ENV=production \
    CADENCE_DATA_DIR=/data \
    CADENCE_LISTEN_HOST=0.0.0.0 \
    CADENCE_LISTEN_PORT=8080 \
    CADENCE_SIDECAR_BIN=/opt/cadence/cadence-ts3 \
    CADENCE_YTDLP_PATH=/opt/venv/bin/yt-dlp \
    CADENCE_FFMPEG_PATH=/usr/bin/ffmpeg \
    CADENCE_DASHBOARD_DIR=/opt/cadence/dashboard
# FFmpeg + Python for yt-dlp (kept current via pip in a venv).
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg python3 python3-venv ca-certificates \
    && python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir -U yt-dlp \
    && apt-get clean && rm -rf /var/lib/apt/lists/*
WORKDIR /opt/cadence
COPY --from=sidecar-builder /cadence-ts3 /opt/cadence/cadence-ts3
COPY --from=bot-builder /repo/apps/bot/dist /opt/cadence/app
COPY --from=dashboard-builder /repo/apps/dashboard/dist /opt/cadence/dashboard
RUN mkdir -p /data && chown -R node:node /data /opt/cadence
USER node
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD node -e "fetch('http://127.0.0.1:8080/api/health').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"
ENTRYPOINT ["node", "/opt/cadence/app/main.mjs"]
