# SPDX-License-Identifier: Apache-2.0
FROM python:3.13-slim-bookworm@sha256:e7eb637a371cde6969075753238611dfda78dc9eeea4b5790708ebf4f1addee7 AS source
WORKDIR /src
ADD --checksum=sha256:99e20b45dc75293abad3a795957de1a5302e16bdbc707c93550aaf20c9891baf https://codeload.github.com/quickjs-ng/quickjs/tar.gz/refs/tags/v0.19.0 /tmp/qjs.tar.gz
RUN tar xzf /tmp/qjs.tar.gz --strip-components=1
COPY adapt.py rows.js guest.c ./
RUN python adapt.py

FROM ghcr.io/webassembly/wasi-sdk:wasi-sdk-35@sha256:0a1e96c278f235f8c93ec53da49d3267c44dcea4125c956e438e56fbaf19304b AS compiler
WORKDIR /src
COPY --from=source /src .
ENV SOURCE_DATE_EPOCH=0
# One guest for each setting. They differ only in their fixed memory.
RUN mkdir /raw && for guest in guest:134217728 guest-large:536870912; do \
    bytes=${guest#*:}; \
    /opt/wasi-sdk/bin/clang -std=gnu11 -O3 -DNDEBUG -D_GNU_SOURCE \
    -mexec-model=reactor -mno-simd128 -mno-bulk-memory -mno-bulk-memory-opt \
    -Wl,--strip-all,--initial-memory=$bytes,--max-memory=$bytes,-z,stack-size=2097152 \
    guest.c dtoa.c libregexp.c libunicode.c -o /raw/${guest%:*}.wasm || exit 1; done

FROM source AS localize
COPY --from=compiler /raw /raw
COPY localize.py .
RUN python localize.py

FROM scratch
COPY --from=localize /out /
