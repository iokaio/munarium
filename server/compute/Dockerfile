# syntax=docker/dockerfile:1
# SPDX-License-Identifier: Apache-2.0
# The compute worker: one dynamically linked glibc binary with the interpreter
# inside, on a base image without a shell or a package manager. Build it from
# server/, because the worker shares the private protocol and the CSV reader
# with Server:
#
#   docker build -f compute/Dockerfile -t munarium-compute-worker .
#
# Dockerfile.dockerignore lists the files that the build may see.

# Include compute/Cargo.lock from the source context in the dependency SBOM.
ARG BUILDKIT_SBOM_SCAN_CONTEXT=true
# A mirror of Docker Hub, such as mirror.gcr.io, serves the same digest.
ARG DOCKER_HUB=docker.io

# The only source of libgcc_s.so.1, which the worker needs beside glibc.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS cc

FROM --platform=$BUILDPLATFORM $DOCKER_HUB/library/rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder
ARG TARGETARCH
ARG BUILDKIT_SBOM_SCAN_STAGE=true
# Compile on the builder's own processor. Another target needs its linker and
# C library, and Wasmtime's compiler for that target.
RUN case "$TARGETARCH" in \
      amd64) gnu=x86-64 ;; \
      arm64) gnu=aarch64 ;; \
      *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && if [ "$TARGETARCH" != "$(dpkg --print-architecture)" ]; then \
      apt-get update \
      && apt-get install -y --no-install-recommends "gcc-$gnu-linux-gnu" "libc6-dev-$TARGETARCH-cross" \
      && rustup target add "$(echo "$gnu" | tr - _)-unknown-linux-gnu"; \
    fi
WORKDIR /build
COPY . .
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CARGO_PROFILE_RELEASE_STRIP=symbols
RUN --mount=type=cache,id=munarium-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=munarium-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=munarium-compute-target-${TARGETARCH},target=/build/compute/target \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-gnu ;; \
      arm64) target=aarch64-unknown-linux-gnu ;; \
    esac \
 && cd compute \
 && cargo build --locked --release --target "$target" -p worker -p engine \
        --features wasmtime/all-arch \
 && mkdir -p /out \
 && cp "target/$target/release/worker" /out/
# Take the two Debian packages of libgcc_s.so.1 whole: the library, its license
# and the package records that a vulnerability scan and the SBOM read. The
# checksums of the records show that no file is missing or changed.
RUN --mount=type=bind,from=cc,target=/cc \
    cd /cc \
 && records=var/lib/dpkg/status.d \
 && sed 's/^[0-9a-f]*  //' "$records/libgcc-s1.md5sums" "$records/gcc-12-base.md5sums" > /tmp/files \
 && printf '%s\n' usr/share/doc/libgcc-s1 "$records/libgcc-s1" "$records/libgcc-s1.md5sums" \
        "$records/gcc-12-base" "$records/gcc-12-base.md5sums" >> /tmp/files \
 && mkdir /gcc \
 && xargs cp --parents --preserve=mode,timestamps,links -d -t /gcc < /tmp/files \
 && cd /gcc \
 && md5sum --check --strict "$records/libgcc-s1.md5sums" "$records/gcc-12-base.md5sums"

# glibc without OpenSSL: the worker's TLS is rustls.
FROM gcr.io/distroless/base-nossl-debian12:nonroot@sha256:be40c00dfabd86576d92666e87e406714d5618342de1a0c213ad232de255172e
ARG SOURCE_REVISION="unknown"
ARG BUILD_VERSION="1.7.0"
LABEL org.opencontainers.image.source="https://github.com/iokaio/munarium" \
      org.opencontainers.image.revision=$SOURCE_REVISION \
      org.opencontainers.image.version=$BUILD_VERSION \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.title="Munarium compute worker"
COPY --from=builder /gcc/ /
COPY --from=builder /out/worker /worker
COPY LICENSE NOTICE compute/THIRD_PARTY_NOTICES.md compute/guest/THIRD-PARTY-NOTICES.txt /usr/share/licenses/munarium/
USER 65532:65532
# The private protocol over mutual TLS. The operations listener stays on loopback.
EXPOSE 50052
ENTRYPOINT ["/worker"]
