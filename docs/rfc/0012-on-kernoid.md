---
title: "0012 On kernoid"
parent: Design
nav_order: 12
---

# 0012 On kernoid: the core becomes kernoid's foundation, aktujo keeps the documents

State: draft. Replaces [0001](0001-architecture.md) as far as the core goes, and changes [0004](0004-archive-0.1.md)
(the relay), [0006](0006-apps-and-sdk.md) (the SDK and the apps), [0009](0009-streams.md) and
[0011](0011-servers-and-accounts.md) (who builds what). The direction was decided by the maintainer on 2026-11-19
(kernoid RFC 0008, decisions 1, 5 and 6); the steps are a proposal.

## Summary

aktujo built a core of its own – originals by hash, an event log that merges by union, the keys of a space's members,
SQLite on a device, sync, a relay. Since 2026-11-19 kernoid is the core of a suite, and aktujo is an add-on to it. kernoid
took aktujo's core over as it was at aktujo 0.4.1 and released it as its **foundation** with kernoid 0.5.1 on
2026-11-20, together with **streams** – the mechanism of [0009](0009-streams.md) – and a relay that keeps them
([kernoid RFC 0010](https://github.com/kernoid/kernoid/blob/main/rfcs/0010-foundation.md),
[RFC 0012](https://github.com/kernoid/kernoid/blob/main/rfcs/0012-streams.md)).

This document says how aktujo moves onto it:

- **The core goes.** `aktujo-base`, `-blob`, `-log`, `-crypt`, `-store`, `-sync` and `-relay` are replaced by
  kernoid's crates; aktujo keeps none of its own.
- **Documents stay aktujo's.** Documents, kinds, recognition, scanning, the catalog, the SDK, the program and the apps
  are aktujo's – and they move from one log per space onto **streams**, in one format change, with nothing kept from
  0.4.
- **What aktujo designed after 0.4.1** ([0007](0007-erasure-and-locks.md)–[0011](0011-servers-and-accounts.md)) is
  split: the generic mechanism is kernoid's (much of it is there), what is about documents stays aktujo's.
- **Accounts** for the server mode come from kernoid (`kernoid-auth`, or kernoid's identity built in).
- **The apps** are put together from kernoid's Flutter packages, with a feature package of aktujo's own.

## Decided

By the maintainer, 2026-11-19 (kernoid RFC 0008, section 1):

1. kernoid is the core of a suite; aktujo (documents, the archive, signing) is an add-on to it.
2. The files, JMAP and end-to-end parts aktujo built become kernoid's; aktujo keeps what is about documents.
3. Order: kernoid 0.5.1 completes this and works; **then aktujo moves onto it**, then notenwart and spezado.
4. Nothing is kept compatible with aktujo 0.4 ([0009](0009-streams.md), decision 6).

By the maintainer, 2026-11-20:

5. **`aktujo relay` goes.** A relay of aktujo's spaces is always a kernoid; aktujo keeps no relay of its own (section 1).
6. **The server mode builds kernoid's identity in** (`kernoid_server::embedded`); the server program is distributed
   under AGPL-3.0-only (section 4). Since kernoid 0.6.0 its server's crates are AGPL-3.0-or-later, so the program
   stays AGPL-3.0-or-later as distributed too.
7. **The old core crates are deprecated** with a last version 0.4.2, nothing yanked (section 6).
8. **No import of 0.4:** an export of 0.4 is not read by 0.5 (section 2).

By the maintainer, 2026-11-26:

9. **The review of `kernoid_crypt::stream` and `pq`** (section 8, item 6) is the reading by Fable 5.2 that led to the
   fixes of kernoid 0.7.0; it is enough for releases before 1.0. A review by someone who reviews cryptography stays
   wanted before aktujo is stable.
10. **Offline is kernoid's:** a space of streams made on a device without a relay, a relay added later, and writing
    offline with a queue that `sync` sends are added to `kernoid-spaces` by kernoid (section 8, item 9) – aktujo keeps
    no queue of its own. Delivered with kernoid 0.8.0 (section 8).

## 1. The core: kernoid's crates

| aktujo (0.4.1) | kernoid (0.5.1) | Licence | Where |
|---|---|---|---|
| `aktujo-base` | `kernoid-core` (its name since the version after 0.10.1) | MIT | crates.io |
| `aktujo-blob` | `kernoid-blob` (features `object`, `s3`; streamed, ranges, `with_prefix`, async – as at aktujo 0.4.1) | MIT | crates.io |
| `aktujo-log` | `kernoid-log` | MIT | crates.io |
| `aktujo-crypt` | `kernoid-crypt` (with `pq` and `stream`) | MIT | crates.io |
| `aktujo-store` (SQLite), `aktujo-sync` | `kernoid-spaces` (`store`, `streams`; features `sqlcipher`, `native`) | MIT | crates.io |
| `aktujo-relay` | `kernoid-relay` – the service `relay` of a kernoid installation | **AGPL** | kernoid's repository; on crates.io since 0.6.0 (checked 2026-11-25) |
| `aktujo-store` (PostgreSQL, `PgStore`) | – (not taken over, kernoid RFC 0010, section 2) | – | – |

The mapping is kernoid RFC 0010, section 2. The crates of kernoid were published as 0.5.1 on 2026-11-20 and as 0.6.0 on 2026-11-21 (crates.io,
checked 2026-11-25).

- **Labels.** aktujo passes its own `Domain` – `{ label: "aktujo/crypt", scheme: "aktujo" }`, as today
  (`aktujo-crypt`'s `Domain::AKTUJO`) – so that its keys open nothing of kernoid's or another program's. It lives in
  `aktujo-core`, the only place aktujo names it.
- **Dependencies.** `aktujo-core`, `-rules` and `-service` depend on `kernoid-core`, `-blob`, `-log`, `-crypt` and
  `-spaces` from crates.io, as ranges (`0.6` since step 2, `0.7` since 2026-11-26, `0.8` since 2026-12-16). The SDK stays MIT: none of these is copyleft, and CI's check that nothing
  under the SDK is copyleft stays. kernoid's crates join `aktujo/models` as an exception to the rule that a dependency
  is at least 14 days old (`CONTRIBUTING.md`): they are releases of the same maintainer.
- **The relay.** A space of aktujo is kept by kernoid's relay: an installation with `[services] relay = true` and
  `aktujo` in `relay.domains`, below `/relay/aktujo/v2/spaces/…`. A relay alone is a kernoid with every other service
  off (kernoid RFC 0008, section 5) – it needs PostgreSQL; object storage only beyond 64 KiB per envelope (kernoid RFC
  0010, section 4).
- **`aktujo relay` goes.** [0004](0004-archive-0.1.md) let a person run a relay on their own computer with SQLite.
  kernoid's relay runs on PostgreSQL only, and kernoid keeps SQLite out of its server (kernoid `CLAUDE.md`). The command
  is removed; `docs/install.md` shows a kernoid that is a relay alone, in Compose. Decided (maintainer, 2026-11-20): aktujo
  keeps no relay of its own – no second implementation of kernoid's protocol to keep in step. The price: a person who
  runs a relay runs PostgreSQL, and object storage for envelopes beyond 64 KiB – which most documents' originals are.
  Whether kernoid's relay may keep them in PostgreSQL (`[blob] kind = "database"`) for a small installation: **OPEN**
  (kernoid, section 8). kernoid RFC 0010, section 4, still says aktujo keeps a relay on SQLite – kernoid's to update.

## 2. Documents onto streams

What aktujo keeps – `aktujo-core`, `-extract`, `-rules`, `-scan`, `-service`, `-api`, `-web`, `-tui`,
`-i18n`, `aktujo`, the catalog, the models – stays aktujo's. The events of `aktujo_core::doc` (versions, fields, kinds,
`document_read` …) are no longer written into one log per space (`aktujo-sync`'s `Replica`) but into **streams**
(`kernoid_spaces::streams::Streams`, sealed by `kernoid_crypt::stream`), as [0009](0009-streams.md) lays them out:

| Stream | aktujo's events in it |
|---|---|
| space (`Streams::space_stream`) | kinds (`kind_defined`, `kind_removed`), catalog sources, settings, roles, persons' pseudonyms, links to what is shown to the space |
| person | the person's name, links to what is shown to it |
| folder | its name and settings, links to its documents and to folders in it (labels become folders, [0008](0008-visibility.md)) |
| document | the document's events: versions, fields, read text, locks, purge; its originals (`Streams::put_original`, in parts of 16 MiB) |

- **One stream per document.** A document is made with `Streams::new_stream` below the stream that shows it (the space,
  a folder or a person), its originals belong to it, and purging it removes the stream at the relay
  (`Streams::purge`).
- **The device's store.** The SDK keeps `kernoid_spaces::store::Store` with the feature `sqlcipher`; aktujo's own
  tables (search with FTS5, what was read, watched folders) stay beside it through `Store::connection`, as today. The
  seed stays in the system's key store (`aktujo-service`, `system-keys`) – kernoid RFC 0012 leaves that to each program
  (section 11).
- **Projection.** The SDK builds documents from the streams it can open, as it builds them from the log today; what a
  device cannot open it does not know of ([0009](0009-streams.md), section 7).
- **Nothing kept.** A space of 0.4 is not read by 0.5. Export (a folder or a ZIP) and import stay, for 0.5's own
  format; an export of 0.4 is not read (maintainer, 2026-11-20).

## 3. What aktujo designed after 0.4.1

| RFC | Already in kernoid 0.5.1 | kernoid still has to add | Stays aktujo's |
|---|---|---|---|
| [0007](0007-erasure-and-locks.md) Erasure and locks | purging a stream with its originals (`Streams::purge`, permission `purge`); removing a person and a device, new generations when due (kernoid RFC 0012, section 8); persons with identities `p-…` | – | owners, private documents, locks and unlocks (rules, by time), the person's sealed name and pseudonyms, what happens when a person leaves, recovery codes of a person for what is private (`Streams::add_person` gives one – how aktujo offers it is aktujo's) |
| [0008](0008-visibility.md) Visibility | links into streams and to persons (`new_stream` below a parent, `share`, `link_below`); a device follows only what it can open | groups as a stream kind of the foundation, if more than one program needs them – **OPEN** (until then aktujo's: a group is a stream with links) | audiences, folders and what they pass on, guest links, branches and merging, search over what a device reads |
| [0009](0009-streams.md) Streams | the whole mechanism: streams, generations, the tree of keys, tokens, protocol 2 of the relay, follow, removing, `server` in the roster, hybrid keys (`pq`) | a review of `stream` and `pq` by someone besides their author (kernoid RFC 0012, section 11) | the permissions beyond `write`, `members`, `purge` (`roles`, `groups`, `share`, `link`, `lock`, `unlock`) and the roles Admin, User, Guest – data of the space stream, checked by the devices at a record's `at` |
| [0010](0010-signatures.md) Signatures | – | – | all of it: `aktujo-sign`, after its spike |
| [0011](0011-servers-and-accounts.md) Servers and accounts | accounts, sign-in, sessions, tenants (`kernoid-auth`, `kernoid_server::embedded`, kernoid RFC 0009) | a **server as a node** that keeps streams on PostgreSQL – `kernoid-spaces` is SQLite only and kernoid keeps SQLite out of its server (kernoid RFC 0010, section 8: "with aktujo's server mode") | organisations' spaces, the link account → person, acting `for` a person, filtering by audience, the web app's administration |

## 4. The server mode

[0011](0011-servers-and-accounts.md) wanted a crate taken out of kernoid; kernoid 0.5.1 has it in two forms (kernoid RFC
0009):

- **Beside a kernoid:** `aktujo-api` signs people in through `kernoid-auth` (crates.io, AGPL) – OpenID Connect against
  a kernoid or any provider, the program's own sessions, the `Principal` with tenant and project roles. An
  organisation is a **tenant** of that kernoid; server and organisation administrators are kernoid's roles; rights in a
  space stay aktujo's.
- **Built in:** `aktujo serve --config server.toml` starts kernoid's identity in its process
  (`kernoid_server::embedded::Embedded`, `kernoid-server` without default features), its tables in the schema
  `kernoid` of aktujo's PostgreSQL database, aktujo's routes behind kernoid's layers. kernoid's paths (`/login`, `/app`,
  `/v1`, `/graphql`, `/oauth/v2`, `/oidc/v1`, `/idp`, `/scim/v2`, `/.well-known/…`) are not aktujo's; aktujo's API moves
  below `/aktujo/` in server mode. `kernoid-server` comes from crates.io since
  kernoid 0.6.0; before, it was taken by git at a tag, and `aktujo` could not have been published with it.
- **Licence:** kernoid RFC 0009, section 6, had the program distributed under AGPL-3.0-only with kernoid's identity
  built in; since kernoid 0.6.0 every crate of kernoid's server is AGPL-3.0-or-later, and so the program stays
  AGPL-3.0-or-later as distributed.
- **Personal mode** ([0011](0011-servers-and-accounts.md), section 1) stays without accounts, on `localhost`.

Decided (maintainer, 2026-11-20): **built in.** aktujo's server is AGPL anyway; with kernoid's identity since
kernoid 0.6.0 it stays AGPL-3.0-or-later. `kernoid-server` is on crates.io since 0.6.0.

Decided (maintainer, 2026-12-24): **beside a kernoid as well**, in the same version. Built in needs PostgreSQL for the
accounts; beside another provider everything a server keeps can be in SQLite.

## 5. The apps

`aktujo/apps` today is a Flutter app with a bridge of its own on `aktujo-service` ([0006](0006-apps-and-sdk.md)). On kernoid
(kernoid RFC 0011):

- The app is put together from `kernoid_shell`, `kernoid_ui` and `kernoid_l10n`, and a feature package of aktujo's own,
  **`aktujo_documents`** (documents, capture and scanning, kinds and catalog, search, export), MIT, in `aktujo/apps`
  under `packages/`. Under aktujo's name, bundle and brand (`KTokens` from `aktujo/brand`: seal red, Space Mono).
- **One native library:** aktujo's bridge crate (`aktujo_bridge`) depends on `aktujo-service` and on kernoid's kit, and
  generates its own Dart code (kernoid RFC 0011, section 4). Whether kernoid's feature packages and the shell can call
  aktujo's bridge, or aktujo's bridge generates kernoid's API again, is a **spike** – the first step for the apps.
- **Without a server.** aktujo's app is first a personal archive on one device, with sync through a relay later. The
  shell starts with a login to a kernoid; **kernoid has to add** a start without an account, with features that need
  none.
- Files in the system's file manager stay kernoid's app's (kernoid RFC 0011, section 5).

## 6. crates.io

aktujo's seven core crates are on crates.io up to 0.4.1. Decided (maintainer, 2026-11-20): a last version
**0.4.2** of each, with a README that points to the kernoid crate replacing it, and the crate marked deprecated
(`[badges] maintenance = { status = "deprecated" }`); nothing yanked, since yanking breaks whoever pinned it. The crates
aktujo keeps go on as 0.5.0.

## 7. Steps

Each step ends with every check green (`CLAUDE.md`, Checks) and is a commit of its own; pushing as the maintainer says.

1. **This document** – accepted by the maintainer.
2. **The core swapped, behaviour unchanged where possible:** `aktujo-core`, `-rules`, `-service` on `kernoid-core`,
   `-blob`, `-log`, `-crypt`; `aktujo-base`, `-blob`, `-log`, `-crypt` moved to `_to_delete/` (outside the
   repository, as the rules say for anything removed). Done 2026-11-25 on kernoid 0.6.0: `aktujo-store`, `-relay` and
   `-sync`, which go in steps 3 and 4, are on kernoid's crates until then; aktujo's labels are
   `aktujo_core::CRYPT_DOMAIN`.
3. **Spaces on streams:** the SDK on `kernoid_spaces::streams` with aktujo's `Domain` – founding, inviting, joining,
   recovering, writing, following, originals, purging; `aktujo-store` and `-sync` go. Tests: two devices against a
   kernoid with the relay (as `kit/spaces/tests/server.rs` does), in CI on Linux.
4. **The relay:** `aktujo relay` and `aktujo-relay` go;
   `aktujo-api` and the TUI name a relay's URL instead; docs for a kernoid as relay.

   Steps 3 and 4 done together on kernoid 0.8.0 (2026-12-17), since the relay of protocol 1 cannot carry streams: a
   space is founded on the device and brought to a relay later; the space stream holds its name and kinds, each
   document has a stream of its own below it, and the event `original_kept` names the parts kernoid keeps of an
   original by the hash of its plaintext. The data folder is in format 2 (one of 0.4, format 1, is refused) and an
   export in form 2. An invitation is for another device of the same person or for another person, with the
   permissions whoever joins gets – none: reading; at most what the inviting device has (kernoid 0.8.2,
   `Streams::invite_with`, asked 2026-12-17); changing them later is asked of kernoid. Purging is
   not in it: aktujo 0.4 had none, it comes with step 5 ([0007](0007-erasure-and-locks.md)). Tests against a kernoid
   with the relay alone, open for a tenant (`KERNOID_TEST_RELAY`), in CI on Linux. kernoid 0.8.0 left out the
   runtime role's right to update `relay_streams` (`bytes`), which writing to a stream needs; reported 2026-12-17,
   fixed in kernoid 0.8.1 (migration 0061), and CI runs the relay of 0.8.2. Changing permissions later and
   permissions of persons remain OPEN at kernoid.
5. **Folders, persons, roles and permissions** of [0007](0007-erasure-and-locks.md)–[0009](0009-streams.md) as
   aktujo's data in its streams – labels become folders.

   Done 2026-12-19 on kernoid 0.8.2: folders are streams of their own (`folder_made`, filed documents, folders in
   folders, settings inherited – an audience, a kind and an owner offered, retention rules); a document has an owner
   (the space or a person) and an audience (the space, persons, groups, until a day; none: private), and both are
   carried out with kernoid's links and shares – narrowing takes a stream's parent away and renews its key when
   due: what was written before stays readable to whom it was shown, also if it was not yet synchronised; a document
   meant for few is added with its audience. Roles (`admin`, `user`, `guest`, and any defined) with rights (`read`, `write`, `members`, `roles`,
   `groups`, `share`, `link`, `lock`, `unlock`, `purge`) are data of the space stream; every event is checked against
   the rights its author had at its time, on every device alike, and refused ones are listed as conflicts. Locks fix a
   revision (its snapshot kept as an original) with the frontier its device had seen; lock rules lock documents a
   number of days after a date, folders' retention rules put them into the bin – applied by a device with the right
   after every round of synchronising. Purging deletes a document's stream at the relay and everywhere; a person who
   leaves hands their documents to the space or another person, or – asked to be forgotten – has them purged and
   their name (kept in a stream of its own) erased. Guest links are made in the stream of what they show and served
   by `aktujo serve --guests`. Branches and merging (RFC 0008) are not in it. OPEN at kernoid: changing a device's
   permissions later (purging needs kernoid's `purge` even for one's own documents), rights checked by the relay's
   order instead of a device's clock, a document's reach narrower than its folder's, groups changed by anyone but
   their key holders; OPEN here: a relay that serves guest links without reading them.
6. **Version 0.5.0** of aktujo's crates and the program; the core's crates as section 6 decides. Prepared
   2026-12-19, before step 8: the server mode comes in a later version.
7. **The apps:** the bridge spike, then `aktujo_documents` on kernoid's shell (needs the start without an account).
8. **The server mode** ([0011](0011-servers-and-accounts.md)), with kernoid's identity built in and, since the
   maintainer decided so on 2026-12-24, with `kernoid-auth` beside it. Built on kernoid 0.10.0: `aktujo-server`, how to
   run it is in [A server for many people](../server.md). In **version 0.7.0** of aktujo's crates and the program.
9. **kernoid 0.10.0** (section 9) – on its release of 2026-12-24, as **version 0.6.0** of aktujo's crates and the
   program. The apps (step 7) and the server mode (step 8) follow.

## 8. What kernoid must deliver first

For kernoid's session to take up – nothing here is changed in kernoid's repository from aktujo:

1. **`kernoid-relay` on crates.io** – not needed: a relay is always a kernoid (decision 5). If `kernoid-server`
   is published with its feature `relay`, `kernoid-relay` comes along – aktujo builds it without.
2. **`kernoid-server` on crates.io** for building identity in (kernoid RFC 0009, section 3, OPEN there) – needed by
   step 8 (decision 6).
3. **A server as a node with keys, on PostgreSQL:** the stream store of `kernoid-spaces` behind a trait with a
   PostgreSQL backend (or a server-side crate), so that a server can hold every key of a space, write when due and act
   for people (kernoid RFC 0010, section 8) – needed by step 8.
4. **`kernoid_shell` without an account:** an app that starts on the device, with features that need no server, and a
   login added later – needed by step 7.
5. **Several bridges in one native library** (kernoid RFC 0011, section 4, OPEN there) – the spike of step 7, together.
6. **A review of `kernoid_crypt::stream` and `pq`** (kernoid RFC 0012, section 11) – before aktujo 0.5.0 is released
   for use.
7. **Groups** as a kind of stream of the foundation, if kernoid wants them there (section 3) – otherwise aktujo's.
8. **A small relay without object storage:** envelopes beyond 64 KiB in PostgreSQL (`[blob] kind = "database"`) for a
   relay alone – wished for, not needed (section 1).
9. **Streams offline** (decision 10): `kernoid_spaces::streams` 0.7.0 founds a space only at a relay, and every write,
   new stream, original, share, link and purge goes to the relay at once. aktujo is first an archive on one device:
   it needs a space of streams founded without a relay, a relay added to it later (roster, streams, records and
   originals sent), and writes queued while the relay is out of reach – sealed again when a stream got a new
   generation meanwhile –, sent by `sync`. Needed by step 3; asked of kernoid on 2026-11-26.

Delivered with kernoid 0.7.0 (2026-11-26, crates.io checked the same day): items 1 and 2 (`kernoid-relay` and
`kernoid-server` on crates.io, AGPL-3.0-or-later), 3 (`kernoid-relay`'s feature `node`: a server's spaces of streams in
PostgreSQL, `Streams<Node>`, `StreamBackend`), 4 (`KFeature.onDevice`, `startOnDevice`), 5 (a program's crate on
`kernoid_bridge` as the app's one native library, `Program`, `programCall`/`programWatch` – checked on macOS in debug
builds, other platforms OPEN there), 6 (decision 9), 7 (groups: `new_group`, `show_to_group`, `remove_from_group`) and
8 (`[blob] kind = "database"` for a relay, `deploy/compose/relay.yaml`). The format of protocol 2 changed in 0.7.0 –
nothing of aktujo's was on it yet.

Delivered with kernoid 0.8.0 (2026-12-16, crates.io checked the same day): item 9. `kernoid_spaces::streams::Streams`
founds a space without a relay (`found_local`) and adds one later (`publish`, from the founding device only); `write`,
`new_stream`, `share`, `link_below`, `put_original` and `purge` take effect locally at once and wait in a queue in the
store until `sync` sends them, sealed with the newest generation when they are sent; reading is local (`with_blobs` for
originals). It breaks the API (`relay()` returns an `Option`, `SyncError::Unreachable`, `StreamsReport` with `sent`,
`rejected`, `queued` and `local`) and moves the store to schema 3; the protocol is unchanged.

Steps 2 and 5 need none of these.

## 9. On kernoid 0.10.0

kernoid's RFCs are called KPR since 2026-12-20, with the same numbers: kernoid RFC 0012 above is KPR 0012.

**Taken over** – what aktujo had of its own, or from elsewhere, and kernoid has as a building block:

| Before | Now |
|---|---|
| `kernoid-log` | `kernoid-core`, feature `log` (the crate is gone since 0.9.0) |
| aktujo's tables and queries on FTS5 | `kernoid-search` (KPR 0017): words folded and stemmed by language, a query language, excerpts. |
| `ureq` for the catalogs | `kernoid-http`, the client `kernoid-spaces` has anyway |
| `argon2` for the passwords of guest links | `kernoid-crypt`, feature `password` |
| `clap` | `kernoid-runtime`, feature `cli`; the commands are the same |
| a kernoid in containers for the tests of syncing, on Linux only | `kernoid-relay` in the tests' own process, in memory (its feature `testing`), on every platform |
| `keyring` for the key of a data folder | `kernoid-crypt`, feature `keystore` |
| the ZIP writer of the export, `crc32fast`, `hex` | `kernoid-codec`, features `zip` and `base64` |
| percent-encoding and HTML escaping in the API | `kernoid-codec`, feature `percent`; `kernoid-markup`, feature `xml` |
| comparing the secrets of guest links, their proofs | `kernoid-crypt`, feature `secret` |
| `axum::serve` | `kernoid-runtime`, feature `serve`: for the guests' address a limit of connections, and of requests and bodies of each address (`gate`), also behind a proxy; idle ones closed, an end on SIGTERM too |

The calendar of days (`day_of`, `days_of`) is `jiff`'s now, which kernoid uses as well.

**The data folder** is in format 3. kernoid 0.10.0 starts its database anew, at schema 1, and reads none from before;
aktujo keeps no way over either (maintainer, 2026-12-24: compatibility does not matter for now). Without a format of
its own a folder would be harmed by the other version: 0.5 takes schema 1 for an old one of its own. So each refuses the
other's and leaves it as it is.

**Joining without the relay.** A request to join is kept when the relay cannot be reached, and sent with the next
synchronisation (`Streams::join`, `Streams::waiting`).

**A role reaches the relay.** Giving a person a role now changes what the relay lets the person's devices do – `write`,
`members`, `purge` – with `Streams::set_permissions`. This closes an open point of step 5. A person without a role given to them has
the one that follows from what their devices could do *when they joined*, not from what they may do now: otherwise
taking a permission away would take the rights from what they wrote before.

**Kept**, with the reason:

- **Rights and roles** as data of the space stream, not `kernoid-access`: a space defines roles of its own, and every
  event is checked against the rights at its time – the format of 0.5.
- **Reading a ZIP:** an import reads one file of the archive at a time, since an export may be larger than the memory;
  kernoid's reader takes an archive whole. CRC and inflating are kernoid's. Wished for: a reader on `Read + Seek`.
- **`miniz_oxide`** for the pictures in the PDFs of `aktujo-scan`: kernoid's deflate wrote the fixed Huffman codes only.
  A page of text at 300 dpi took 60 KB instead of 9 KB in grey, 7.5 KB instead of 1.2 KB in black and white (measured
  2026-12-23). *Gone since kernoid 0.12, which writes dynamic codes.*
- **`hkdf`** for the key of the database: the derivation must stay what it is, and kernoid's is private.
- **The threads** that read, synchronise and watch folders, not `kernoid-jobs`: what waits follows from the state of the
  documents, so there is no queue to keep.
- **SQLCipher** for the whole database, not `Store::open_sealed`: that seals kernoid's secrets, but not titles,
  read text and the search index.

**`aktujo relay` stays gone** (maintainer, 2026-12-23): decision 5 holds. It is not missed: since 0.10.0 kernoid has the
program `kernoid-relay`, a relay by itself on one file of SQLite, without accounts, PostgreSQL or object storage
([kernoid.dev/relay](https://kernoid.dev/relay/)). By default a space is founded there with a founding
key, which `start_sync` takes and does not keep.

**OPEN:** devices of a space that
synchronise directly, without a relay (KPR 0012, 16 to 22) – such a space cannot be brought to a relay later.

## Open

- **OPEN:** whether aktujo's RFCs 0001 and 0004–0009 get a note that this document replaces parts of them, or stay as
  they are with this one in the index.
