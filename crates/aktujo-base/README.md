# aktujo-base

> **Deprecated.** aktujo moved onto kernoid's foundation with aktujo 0.5.0. This crate is replaced by [`kernoid-base`](https://crates.io/crates/kernoid-base)
> and gets no further versions; 0.4.2 is its last. Nothing is yanked. Why and how: [RFC 0012](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0012-on-kernoid.md).

The base of the aktujo core: the canonical encoding of JSON (RFC 8785, restricted to what the core uses), hashes
`sha256:…`, identities of spaces, bytes as base64url and root objects with their type. No I/O.

Part of the core of [aktujo](https://github.com/aktujo/aktujo) – libraries others build in. The design is in
[RFC 0001](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0001-architecture.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-base) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on the core is AGPL-3.0-or-later.
