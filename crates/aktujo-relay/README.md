# aktujo-relay

> **Deprecated.** aktujo moved onto kernoid's foundation with aktujo 0.5.0. This crate is replaced by a [kernoid](https://kernoid.org) with its relay ([`kernoid-relay`](https://crates.io/crates/kernoid-relay), AGPL-3.0-or-later)
> and gets no further versions; 0.4.2 is its last. Nothing is yanked. Why and how: [RFC 0012](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0012-on-kernoid.md).

The relay of the aktujo core: it holds, per space, the ordered member list and the envelopes of events and originals,
and passes them on to the members. It cannot read them – it checks signatures, the rules of the member list and who
may write, never content. A library (an axum router) and a service.

Part of the core of [aktujo](https://github.com/aktujo/aktujo) – libraries others build in. The design is in
[RFC 0001](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0001-architecture.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-relay) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on the core is AGPL-3.0-or-later.
