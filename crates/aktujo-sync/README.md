# aktujo-sync

> **Deprecated.** aktujo moved onto kernoid's foundation with aktujo 0.5.0. This crate is replaced by [`kernoid-spaces`](https://crates.io/crates/kernoid-spaces) (`streams`)
> and gets no further versions; 0.4.2 is its last. Nothing is yanked. Why and how: [RFC 0012](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0012-on-kernoid.md).

Synchronisation of spaces between the devices of their members through a relay, end-to-end encrypted. A `Replica` is
what one device holds: events and member records (`aktujo-store`), originals (`aktujo-blob`) and its clock. Devices
join by an invitation; when every device is lost, the recovery code adds a new one.

Part of the core of [aktujo](https://github.com/aktujo/aktujo) – libraries others build in. The design is in
[RFC 0001](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0001-architecture.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-sync) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on the core is AGPL-3.0-or-later.
