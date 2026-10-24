# Builds Rust plugins (agentsuite-plugins, builder.rs). The crates in Cargo.lock are fetched
# here, once, so plugin builds run with --network none --offline.
FROM rust:1-slim
RUN rustup target add wasm32-wasip2
COPY Cargo.toml Cargo.lock /tmp/fetch/
RUN mkdir -p /tmp/fetch/src && touch /tmp/fetch/src/lib.rs \
 && cd /tmp/fetch && cargo fetch --locked \
 && rm -rf /tmp/fetch && chmod -R a+rwX "$CARGO_HOME" \
 && mkdir -m 777 /cache
