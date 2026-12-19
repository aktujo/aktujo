# aktujo-blob

> **Deprecated.** aktujo moved onto kernoid's foundation with aktujo 0.5.0. This crate is replaced by [`kernoid-blob`](https://crates.io/crates/kernoid-blob)
> and gets no further versions; 0.4.2 is its last. Nothing is yanked. Why and how: [RFC 0012](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0012-on-kernoid.md).

Originals stored by their SHA-256 hash, on any storage: in memory, in a folder, and – with the feature `object` or
`s3` – in an object store such as S3, MinIO, Garage or Ceph. Bytes are checked against their hash on every read;
damaged bytes are reported, never returned. Originals can be removed, sized and read in byte ranges, and long ones
streamed both ways without holding them in memory: `put_reader`, `open` (checked as it is read) and `open_range`.
`ObjectBlobs` keeps one runtime for all its prefixes (`with_prefix` – one per organisation, say), can use the
program's own (`with_handle`), and has async calls for servers – `stream` hands a stream of parts to an HTTP answer,
with `Range` too.

| Feature | What |
|---|---|
| `object` | `ObjectBlobs` over any store of the crate `object_store` |
| `s3` | `ObjectBlobs::s3` for S3 and S3-compatible storage |

Part of the core of [aktujo](https://github.com/aktujo/aktujo) – libraries others build in. The design is in
[RFC 0001](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0001-architecture.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-blob) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on the core is AGPL-3.0-or-later.
