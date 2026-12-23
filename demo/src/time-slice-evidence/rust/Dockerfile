# SPDX-License-Identifier: Apache-2.0
FROM rust:1.98@sha256:620dbcd124499c59e2406d3741574b5c5838cf9eb9656f0c3a03948f79b02959
ENV CARGO_TARGET_DIR=/opt/target CARGO_BUILD_JOBS=2
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler python3-boto3 python3-psycopg2 && rm -rf /var/lib/apt/lists/* && rustup component add rustfmt clippy
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && printf 'fn main() {}\n' > src/main.rs && cargo build --locked
COPY src/ src/
RUN touch src/main.rs && cargo build --locked --offline
ENTRYPOINT ["/opt/target/debug/time-slice-evidence"]
