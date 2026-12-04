# Demo CSMS image: builds the `csms` example of ocpp-transport and runs it.
#
#   docker build -t ocpp-rs-csms .
#   docker run --rm -p 9000:9000 ocpp-rs-csms                     # OCPP 1.6J
#   docker run --rm -p 9000:9000 ocpp-rs-csms --version 2.0.1     # OCPP 2.0.1
#
# Charge points connect to ws://<host>:9000/ocpp/<charge-point-id>. The server
# speaks plain ws://; put a TLS-terminating proxy in front for wss://.

FROM rust:1.88-slim AS builder

# native-tls (used by the WebSocket client) links OpenSSL.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo build --release --locked -p mobilityhub-ocpp-transport --example csms

FROM debian:bookworm-slim AS runtime

# `upgrade` takes the Debian security fixes published since the base tag was
# built (trivy found fixable HIGH CVEs in libpam, zlib and zstd of
# debian:bookworm-slim on 2026-12-05).
RUN apt-get update \
    && apt-get upgrade -y --no-install-recommends \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && addgroup --gid 1001 --system ocpp \
    && adduser --uid 1001 --system --ingroup ocpp --no-create-home --shell /bin/false ocpp

COPY --from=builder /app/target/release/examples/csms /usr/local/bin/csms

USER ocpp
EXPOSE 9000
ENTRYPOINT ["/usr/local/bin/csms", "--listen", "0.0.0.0:9000"]
