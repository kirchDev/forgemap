# VHS image for rendering the README demo GIF, fully headless.
#
# Build:  docker build -f .github/assets/vhs.Dockerfile -t forgemap-vhs .
# Render: docker run --rm -v "$PWD:/vhs" forgemap-vhs .github/assets/demo.tape
#
FROM rust:1.100.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs minisign.pub ./
COPY src/ src/
COPY shell/ shell/
COPY benches/ benches/
RUN cargo build --locked --release

FROM ghcr.io/charmbracelet/vhs
RUN apt-get update && apt-get install -y --no-install-recommends git && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/forgemap /usr/local/bin/forgemap
