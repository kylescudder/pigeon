# Drives the real desktop app through WebDriver. Extends the Linux development
# image with WebKitGTK's WebDriver, tauri-driver and the repository's Bun.
FROM oven/bun:1.4.4 AS bun
FROM pigeon-linux-dev
RUN apt-get update && apt-get install -y --no-install-recommends webkit2gtk-driver procps \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install tauri-driver --version 2.2.0 --locked
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
