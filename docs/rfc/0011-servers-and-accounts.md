---
title: "0011 Servers and accounts"
parent: Design
nav_order: 11
---

# 0011 Servers and accounts: organisations, sign-in, and a server that acts for people

State: draft. Builds on [0009](0009-streams.md) (a server as one more node, persons, roles) and
[0008](0008-visibility.md) (audiences). Changes [0004](0004-archive-0.1.md) only in that `aktujo serve` gets a second
mode. The direction was decided by the maintainer on 2026-11-19; the mechanism is a proposal. kernoid 0.5.1 has since
given the crate this document asks for, in two forms – `kernoid-auth` beside a kernoid, and kernoid's identity built in
([0012](0012-on-kernoid.md), section 4). Since kernoid 0.10.0 nothing is missing any more; the plan of 2026-12-24, which
the maintainer accepted that day, is worked in below (decisions 6 to 9, section 8).

## Summary

Up to now `aktujo serve` answers one person on their own computer: it listens on `localhost`, has no accounts, and
whoever reaches it may do everything. An organisation – a music school, an office – needs a server that many people
reach from their browsers, that knows who they are, and that serves several organisations at once where a provider
runs it.

- **Accounts come from kernoid.** Signing in – password, passkeys, second factors, single sign-on with an
  organisation's provider – is kernoid's work already. A crate is taken out of kernoid and built into
  aktujo's server; besides, the server trusts any OpenID Connect provider, a kernoid of its own among them.
- **Organisations over spaces.** A server has organisations; an organisation has accounts and spaces. An account is a
  person in each space it belongs to, under a pseudonym of that space.
- **The server acts for people.** In the browser there are no keys; the server holds them (a node with every key,
  [0009](0009-streams.md)), shows each person what their audience allows, and writes what they do in their name.
- **One binary, one container** for a small installation; several instances on PostgreSQL and S3 for a large one.

## Decided

By the maintainer, 2026-11-19:

1. Accounts and sign-in come from **kernoid**: a crate taken out of kernoid first, and besides it any OpenID Connect
   provider, a separate kernoid included.
2. **Every way of signing in** – through kernoid, none of aktujo's own.
3. The crate stays **AGPL** and is used **only by the server** (the program), never by the SDK or the apps.
4. **Organisations over spaces**: a server has organisations; an organisation has accounts and spaces; an account is a
   person in each of its spaces, with a pseudonym of its own there.
5. The **web app of a server trusts the server**: no keys in the browser. End to end stays with the apps and with
   spaces that have no server.

By the maintainer, 2026-12-24:

6. **One node for an organisation** writes for its people with the member `for`; that holds only from a device marked as
   a server's whose person has the new right **`act`** (section 5).
7. **One process for a database** at first; several come later (section 6).
8. **The web app in a small scope** at first: signing in, documents, adding accounts to spaces. Accounts themselves are
   managed in kernoid's web app.
9. **Both ways of signing in**: kernoid's identity built in, and `kernoid-auth` against another provider – the second
   also lets a server run without PostgreSQL (section 4).

## 1. Two modes of `aktujo serve`

| | **Personal** (as today) | **Server** (new) |
|---|---|---|
| Who | one person, on their computer | many people, through their browsers and apps |
| Reached at | `localhost` only | a host name, over TLS (itself or behind a proxy) |
| Accounts | none – whoever reaches it is the person | kernoid's, per organisation |
| Data | a data folder, SQLite, SQLCipher | PostgreSQL – or SQLite, with accounts from another provider –; originals in a folder or S3 |
| Keys | the person's, in the system's key store | the server's own, as a node with every key |

The personal mode stays as [0004](0004-archive-0.1.md) describes it. The server mode is switched on by configuration
(`aktujo serve --config server.toml`) and refuses to start without TLS or a proxy it trusts.

## 2. Organisations

```
server
  └─ organisation            (a music school; kernoid: a tenant)
       ├─ accounts           (kernoid: accounts of the tenant)
       └─ spaces             (the school's library, the office's files …)
            └─ persons       (an account in this space, under this space's pseudonym)
```

- An **organisation** has a name, its accounts, its spaces, and its own rules of sign-in (which ways, which provider
  for single sign-on, whether accounts are made only by invitation). It maps one to one onto a tenant of kernoid.
- Organisations are kept apart by **tenant and node**: each has a node of its own (its spaces, keys and events, under
  the node's name) and founds its spaces at the relay as a tenant of its own. The tables are shared: those of accounts,
  nodes and the relay are kernoid's, and it makes them once for a database. The schema per organisation this document
  proposed first is therefore not possible; backing up or moving one organisation alone is OPEN.
- **Server administrators** make and remove organisations; **organisation administrators** manage its accounts and
  make spaces. Both are roles of kernoid (instance and tenant); rights *within* a space stay the roles of
  [0009](0009-streams.md), section 6.

## 3. Accounts and persons

An **account** is kernoid's: an identity, its ways of signing in, its sessions. aktujo adds nothing to it but the link
to persons:

- In each space an account belongs to, it is a **person** ([0007](0007-erasure-and-locks.md)) with a pseudonym of that
  space. The server keeps the link `(organisation, account) → (space, person)` in tables of its own, **not** in any space's
  streams: members of one space cannot tell that a person of theirs is the same as one of another space.
- **Adding** an account to a space makes a person there with a role; the server writes it into the space stream as
  any member would. **Invitations** are kernoid's (a link); an organisation can say that accounts
  are made only by invitation – no account is made by signing in with single sign-on alone (notenwart: pupils are
  minors).
- The person's **name** in a space is sealed as [0007](0007-erasure-and-locks.md) says; the server fills it from the
  account's name and brings it up to date whenever the account asks for something.
- **The server founds the spaces**, not the person who asks for one: the founder at the relay is a service account of the
  organisation, since a space goes with the account of its founder. Whoever asked becomes its first admin.
  That account must not be deleted while the organisation lives: its spaces are its own at the relay.
- **A space keeps an admin**: the last one is neither removed nor given another role, and an account that is the only
  admin of a space others are in is not erased before someone else has the role.
- **Deleting an account** erases the person in every space of it, as [0007](0007-erasure-and-locks.md) ("When a person
  leaves", forgetting) says: kernoid deletes the account and asks aktujo to erase what it holds
  (`kernoid_server::embedded::Program::holder`). Taking an account out of one space leaves the choices made there; what
  nobody else sees is purged in either case. A space nobody is in any more is removed; if documents in it are locked, it
  stays, and the erasure is held back until they are not. It also waits with documents about which changes are not shown yet,
  and with an empty space that has any ([0007](0007-erasure-and-locks.md), section 4): `GET /erasures` shows an administrator
  of the organisation which, and `POST /erasures/{account}/{space}?confirmed=…` goes on all the same. kernoid then ends the
  erasure with its next run. Deleting an **organisation** removes all its spaces, locked or
  not.
  **Export** of everything about an
  account (GDPR, Articles 15 and 20) gathers its persons' documents, branches and records across spaces.

## 4. Signing in

All of it is kernoid's crate:

- password (argon2id), **passkeys**, **second factors** (TOTP); a one-time **link by email** to sign in, as notenwart
  has it – kernoid sends codes for registering and links for invitations and resetting passwords; a link to sign in:
  OPEN;
- **single sign-on** with the organisation's provider – OpenID Connect or SAML, Microsoft 365, Google Workspace and the
  like – only for accounts that exist, unless the organisation allows otherwise;
- **sessions**: a cookie for the browser (HttpOnly, with protection against cross-site requests), a bearer token for
  apps and the command line.

Besides the crate, a server can **trust an OpenID Connect provider** for an organisation instead – a kernoid running on
its own, or any other (`kernoid-auth`). Then aktujo signs no one in itself; it maps the provider's subject to an account,
and an organisation is a tenant of the provider. Deleting an account there tells aktujo nothing: the person is taken out
of the spaces by hand (kernoid's API for erasure and export comes only with its server).

As built: one provider for a server, and the file says which role lets people in, or that everyone may come. A provider
lists nobody, so the server notes the name and the checked address of whoever signs in, and an account can be added to a
space from then on. A provider without tenants has one organisation. The rows and the relay are in a file of SQLite,
large originals in a folder beside it.

## 5. The server acts for people

A person in a browser holds no key. The server does everything for them and must say so:

- **Reading**: the server opens what the person's audience allows ([0008](0008-visibility.md)) and nothing else – lists,
  search, originals, exports are filtered per request.
- **Writing**: what a person does in the browser, the server writes into the streams with its own device key and a
  member **`for`** naming the person: `{"type": "event", …, "for": "p-…"}`. Every member sees that the server wrote it,
  and for whom; the audit log shows both.
- **When `for` holds.** Every device checks it alike, at the time of the event: the device that wrote it is marked as a
  server's in the roster, its person had the right **`act`** then, and the person named is or was one of the space. Then
  the event counts as that person's: their rights, their documents, not the server's. Otherwise the event is refused –
  it does not fall back to the rights of the device. The mark alone would not do, since a device sets it itself.
- **`act`** is a right like the others ([0009](0009-streams.md), section 6), but no role has it from the start, `admin`
  neither: whoever has it can write as anyone. A server gives itself the role `server` – every right and `act` – when it
  founds a space. A role with `act` is defined, given, changed and taken away only by whoever has `act`, or by the
  founder of the space; so nobody the server acts for can make themselves one, or take the role from the server.
- **What the server does on its own** – reading, rules by time, erasing an account – it writes without `for`, as itself.
- **Guest links** of a server are at `/aktujo/links/<organisation>/g/<id>/<secret>`, one address for all. Wrong passwords
  are counted by address and by link; over the limit even the right one is refused for a while. If the count cannot be
  kept, no password is taken. With `[kernoid]`, the rules of its administration hold for them ([0008](0008-visibility.md),
  section 8).
- **Apps of the same person** sign in to the server and get their person key as [0009](0009-streams.md) decided; from
  then on they write as themselves, end to end, and work offline.

The trust is plain: the server's operator can read and write everything in the organisation's spaces. A space can
leave the server – take its streams to devices and a relay – but what the server had, it may have kept.

## 6. Running it

- **One binary, one container**: the server, the web app, the relay its spaces are kept at, the background work
  (reading, rules, keys due, renewals, lock and retention rules).
- **One process for a database** at first: a node's state is in the memory of its process. The process holds a lease in
  the database and renews it; a second one waits for its end a little over a minute, then refuses to start. Whatever
  aktujo and its nodes write is committed only together with a look at the lease: a process that slept, or was cut off,
  while another took over is refused at its first write, and stops. With `[kernoid]` two things are outside of that: the
  relay in the same process, which refuses a record that does not follow on what it has, and the files of originals. What
  such a process holds in memory it may still show until it notices. The originals are in a folder of the same machine,
  or in S3.
- **Several processes** on one PostgreSQL and one object store come later, with a document of their own, like a
  Kubernetes operator.
- **The server's key** – under which its nodes seal their seeds, the keys of streams and the events – is a secret mounted
  into the container, as [0004](0004-archive-0.1.md) does for a key file. Losing it is losing access; stealing it is
  reading everything. Keeping it in a key management service or hardware: OPEN.
- **Backups**: the database and the originals together, for all organisations at once; restoring brings back sealed data,
  which only the server's key opens.
- **Email** for invitations and links: through kernoid's crate, to a mail server the operator names; what else is
  sent by email belongs to notifications (a document of its own).

## 7. What changes for the program

- **`aktujo-server`** is a crate of its own (AGPL-3.0-or-later): settings, accounts and persons, nodes, background work,
  kernoid's holder for erasure and export. The program has it, `aktujo-minimal` does not.
- **Programs of others** can be built on `aktujo-server` (`Program`, `Server::start_with`): they add routes that know who
  asks, tables, jobs, holders of personal data and a recogniser, and may put a web app of their own in place of
  aktujo's ([Build it in](../embedding.md#on-aktujos-server)). Jobs and holders need accounts of the server's own.
- `aktujo-api` stays one API: each request is answered for the person who asks – in personal mode that of the device –,
  and the server mode serves it below `/aktujo/api/v1`, since `/v1` and `/app` are kernoid's.
- **Not in server mode**, since they are about a device or reach beyond the organisation: watched folders, changing the
  sources of catalogs, joining a space, recovering one, the device's name, bringing a space to a relay, invitations.
- The web app gets sign-in and the persons of a space from the accounts of the organisation.
- The SDK holds its spaces in a store the program chooses, and can act for a person; it stays MIT, without anything of
  the server below it. The apps do not change.

## 8. Building blocks

What kernoid has is taken from it:

| Part | From kernoid | aktujo's own |
|---|---|---|
| Settings | `kernoid_runtime::read`, kernoid's `Config` as a section | its own few keys |
| HTTP, TLS, certificates by ACME, ending | `Embedded::serve`; without it `kernoid_runtime::serve` | – |
| Large uploads | `Embedded::router_with` | the limit, 256 MiB |
| Accounts, signing in, organisations, their web app | `kernoid_server::embedded` | – |
| Signing in at another provider | `kernoid_auth::{relying, web, sessions}` | one type for who asks, over both ways |
| Spaces in the server | `kernoid_relay::node` | – |
| The relay in the process | `kernoid_relay::Relay`, `node::InProcess`, `node::OnlyInProcess` | – |
| Account to person, the lease | `kernoid-db`, collections | what is in them |
| Background work | kernoid's worker, for its own | per organisation the threads the SDK has for reading and synchronising: they work on what is in memory |
| Wrong passwords at guest links | `kernoid_platform::limits` | the limits |
| Erasure and export of an account | `Program::holder` | what aktujo holds of a person |
| Search | `kernoid-search`, in memory | leaving out what the person does not see |

## Open

- **Private documents made on a person's own device** are not opened by the server: it has no key of them.
- **Devices of a person at a server's space**: the relay of a server is reached from inside its process only for now;
  the apps connect later.
- **One organisation alone**: backing it up, moving it.
- **The page to sign in** with accounts of the server's own shows kernoid's brand – a wish to kernoid.
- **A space whose founding was cut off** by a crash may be left without the link to the account that asked for it.
- **Importing an export** into an organisation, and **sources of templates** of an organisation's own.
- **Load**: a node folds only what changed in a space; all of it when it starts, after a change of rights, kinds or
  persons, and once a day. Measured with 2,000 tiny files in one space
  ([a server for many people](../server.md#what-it-does-not-do-yet)); scans, OCR and tens of thousands of documents are
  not.
- **The network outside the lock**: files and texts are fetched and brought while nobody holds the workspace
  (`aktujo_service::fetching`, `add_document_with`): kernoid's engine signs the requests while it is held, and they are sent
  afterwards. Large snapshots – of locks and of links to a fixed state – are still brought with it held.
  Synchronising asks for news while nobody holds it ([0009](0009-streams.md), section 3).
- **Memory**: files are taken into memory whole, up to 256 MiB each; how many people read scans at once is not limited
  by the server.
- **The server's keys** in a key management service or hardware.
- **Guests** ([0008](0008-visibility.md), section 8) and signing guests ([0010](0010-signatures.md)): no accounts; whether
  a server keeps anything about them beyond the link.
- **The Kubernetes operator** and **notifications**: documents of their own.
