# aktujo-core

The domain of aktujo, without I/O, on kernoid's foundation: what a title, the name of a space, a folder or a person may
be, identities of kinds made from their names, the events of the streams (a space's name and kinds, folders, groups,
persons, guest links), and access as data: rights, roles, owners, audiences, settings, lock and retention rules.

The module `doc` holds the documents. A document is not a file: it has an identity, a title, a kind, fields, an owner,
an audience, locks and versions, each an original stored by its hash. Everything that happens to a document is an event
in its log (`kernoid-base`, feature `log`); `Documents::from_log` folds them into the state every device agrees on, and
`from_log_checked` leaves out what a lock refuses.

Nothing in it belongs to one trade: kinds of documents – their fields, the words that speak for them, the ways to find
their fields – are data of a space, events like everything else, defined by the people and programs that use it. Every
value read from a document – a field, the kind – is a suggestion with its source; only a person confirms one, and a
suggestion never replaces a confirmed value.

Part of [aktujo](https://github.com/aktujo/aktujo) – used by [`aktujo-service`](https://docs.rs/aktujo-service). The design
is in [RFC 0001](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0001-architecture.md),
[RFC 0002](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0002-documents.md) and
[RFC 0006](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0006-apps-and-sdk.md).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on it is AGPL-3.0-or-later.
