# Munarium 1.6.0 release set

The demo stacks use HTTPS for the Munarium listeners. The Compose TLS jobs
provision certificates and mount the public CA for the demo clients. Matrix
operator pages are in the Matrix group of Server's console. [Local quickstart](../guides/quickstart.md)

| Image | Docker Hub tag | OCI index digest |
|---|---|---|
| `iokaio/munarium` | `1.6.0` | `sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` |
| `iokaio/munarium-matrix` | `1.6.0` | `sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907` |
| `iokaio/munarium-lens` | `1.6.0` | `sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| `iokaio/munarium-lens` | `1.6.0-cuda` | `sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5` |

The demo stacks with Lens use the CPU image. The published Server Python,
.NET, Rust and Java clients are version 1.6.0. The three Java demos resolve
`io.ioka.munarium:munarium-client:1.6.0` from Maven Central. Maven Central also
publishes `io.ioka.munarium:munarium-matrix-client:1.6.0` for Java applications
that use Matrix. Inventory pins the Matrix Python source from
`matrix-clients-v1.6.0`. Time-slice
evidence uses the published Matrix Python and .NET packages and the Matrix Rust
source from the same revision.

| Source | Release revision |
|---|---|
| Server image | [iokaio/munarium at `1a367596`](https://github.com/iokaio/munarium/tree/1a367596977d1bc71dabbc4a9f5d716da84479d7) |
| Server SDKs | [iokaio/munarium at `958c8df4`](https://github.com/iokaio/munarium/tree/958c8df42f5b599f53d9d729ab720c43bbe0c209/clients) |
| Matrix image and SDKs | [iokaio/munarium-matrix at `6c1a5068`](https://github.com/iokaio/munarium-matrix/tree/6c1a506859f5e3fb2a67d5980fef319e44c227fd) |
| Lens images | [iokaio/munarium-lens at `1f9e7fc2`](https://github.com/iokaio/munarium-lens/tree/1f9e7fc2ba6c85313fc9d8b5930f02717770b468) |
