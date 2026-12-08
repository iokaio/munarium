# SPDX-License-Identifier: Apache-2.0
FROM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS build
WORKDIR /build
COPY --from=lens-source Cargo.toml Cargo.lock ./
COPY --from=lens-source src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry cargo build --locked --release --no-default-features

FROM debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
COPY --from=build /build/target/release/munarium-lens /munarium-lens
USER 65532:65532
ENTRYPOINT ["/munarium-lens"]
