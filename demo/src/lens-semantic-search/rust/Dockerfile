# SPDX-License-Identifier: Apache-2.0
FROM rust:1.98@sha256:620dbcd124499c59e2406d3741574b5c5838cf9eb9656f0c3a03948f79b02959
ENV RUSTUP_TOOLCHAIN=1.98.0 CARGO_BUILD_JOBS=2
WORKDIR /app
RUN rustup component add rustfmt clippy
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && touch src/main.rs && cargo fetch --locked
RUN printf 'fn main() {}\n' > src/main.rs && cargo build --locked --offline
COPY src ./src
RUN touch src/main.rs && cargo build --locked --offline
ENTRYPOINT ["/app/target/debug/lens-semantic-search"]
