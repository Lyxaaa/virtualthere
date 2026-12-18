# syntax=docker/dockerfile:1
#
# Builds the two release binaries (virtualthere-server, virtualthere) and ships them in a small
# image that runs as an unprivileged user. Build from the repository root:
#   docker build -f docker/Dockerfile -t virtualthere:demo .

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p vt-cli \
    && mkdir -p /out \
    && cp target/release/virtualthere target/release/virtualthere-server /out/

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin vt
COPY --from=build /out/virtualthere /out/virtualthere-server /usr/local/bin/
USER vt
EXPOSE 3240
CMD ["virtualthere-server"]
