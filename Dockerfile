# Low-latency Unified JAM Server (Rust).
#
# Build:
#   docker build -t unified-jam-server .
# Run:
#   docker run --rm -p 8000:8000 unified-jam-server

FROM rust:1-slim-bookworm AS builder
WORKDIR /build

# Build the dependency graph first so source edits do not rebuild all crates.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs \
    && printf '' > src/lib.rs \
    && cargo build --release --locked

COPY src ./src
COPY public ./public
# Force the real crate (not the dependency cache shims) to rebuild.
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN groupadd --system --gid 10001 jam \
    && useradd --system --uid 10001 --gid jam --no-create-home \
        --shell /usr/sbin/nologin jam

COPY --from=builder /build/target/release/unified-jam-server /usr/local/bin/unified-jam-server

ENV PORT=8000
EXPOSE 8000
USER 10001:10001
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/unified-jam-server"]
