# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock ./

# Pre-build dependencies for fast incremental rebuilds
RUN mkdir -p src \
    && echo "pub fn _cache() {}" > src/lib.rs \
    && echo "fn main() {}" > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src target/release/octistat target/release/.fingerprint/octistat-* target/release/deps/octistat* target/release/deps/liboctistat*

COPY src ./src
RUN rm -rf target/release/octistat target/release/.fingerprint/octistat-* target/release/deps/octistat* target/release/deps/liboctistat* \
    && touch src/lib.rs src/main.rs \
    && cargo build --release --locked --bin octistat \
    && strip /app/target/release/octistat

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --home-dir /data octistat \
    && mkdir -p /data \
    && chown -R octistat:octistat /data

COPY --from=builder /app/target/release/octistat /usr/local/bin/octistat

ENV OCTISTAT_DB=/data/octistat.db
ENV OCTISTAT_BIND=0.0.0.0:8097

VOLUME ["/data"]
EXPOSE 8097

USER octistat
WORKDIR /data

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8097/api/v1/health || exit 1

ENTRYPOINT ["/usr/local/bin/octistat"]
