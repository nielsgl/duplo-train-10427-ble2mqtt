FROM rust:1.100.1-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && touch src/main.rs && cargo fetch --locked
COPY src/ src/
RUN cargo build --release --locked -j 2

FROM debian:bookworm-slim
COPY --from=build /build/target/release/duplo-probe /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/duplo-probe"]
