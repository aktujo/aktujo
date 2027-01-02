<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Changelog

What changes from release to release, for those who run aktujo and those who build on it. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org) –
before 1.0, a minor version (0.8) may change the API and the crates, and says how to upgrade here. Releases up to 0.7.0
are on [GitHub](https://github.com/aktujo/aktujo/releases).

## [Unreleased]

## [0.12.0] – 2027-01-02

An administration's rules hold for guest links, and what a wrong clock dated ahead is named instead of shown. On kernoid 0.14.1.

**Upgrading:**

1. **Back up before the update** – the data folder or the database, the originals and, apart from them, the key
   ([how to](https://aktujo.dev/server.html#backups)). The way back is the backup.
2. Stop the old program, then start the new one. Nothing is to be set.
3. Update all devices of a space soon, and the relay it is shared over: an earlier version still goes along with false times.
4. Look at what the web app or the terminal says about changes that are not shown yet. If a device ever had a wrong clock,
   something can seem to be missing after the update, also what others wrote; it comes by itself.
5. A server with accounts of its own (`[kernoid]`): look at the guest links there are, in the list of each space. Files that can
   run scripts are not shown to guests any more, and every rule you set from now on holds for the old links too.
6. A program built on the crates raises `aktujo-*` to 0.12 and `kernoid-*` to 0.14.1 **together**: with one of them alone it
   would have two versions of kernoid's types. What else changes for it is below.

kernoid's [own notes on the update](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md) say what to look at in spaces there are.

### Added

- **What becomes of other files in guest links to view** is for whoever runs the server to choose: `guest_files` in
  `server.toml`, `--guest-files` beside `--guests`. Files that are neither PDFs nor pictures are refused (as without the
  setting), downloaded or shown; [what each means](https://aktujo.dev/server.html#guest-links). For programs built on
  `aktujo-server`, `Settings` has a new field.
- **A space says what it does not show yet.** What a device with a wrong clock dated more than a day ahead is shown on every
  device once its time has come. Until then the web app and the terminal say how many such changes there are, until when, and
  whose device it was; in the API it is `held_back` of a space. Nothing of it is lost, but something may seem to be missing
  until then, also right after this update.
- **The rules of an administration hold for guest links.** On a server with accounts of its own, kernoid's rules for links –
  whether there are any, how long they last, whether they need a last day or a password, whether files may be saved – and for
  files that can run scripts hold for every guest link, old and new, from the next request on, for the server, an organisation
  or a single space. The document shows which link is closed and why;
  [the rules](https://aktujo.dev/server.html#rules-for-guest-links). In the API a link has `open`, `closed_by`, `ends` and
  `may_download`, a refusal `policy` and `origin`, and `GET /spaces/{space}/link-rules` says what is allowed.
- **Every guest link of a space in one list**, in the web app where the space is shared: what it leads to, whether it is open and
  why not, and revoking it. Everybody sees the links to what they can see. In the API it is `GET /spaces/{space}/links`, and a
  link says whether its document is `in_bin`; for programs built on the crates, `Workspace::all_links`.

### Changed

- aktujo builds on kernoid 0.14.1. What changes in kernoid itself – new passwords that are easy to guess are refused, rules for
  what people may do, and what its relay asks of a device that joins a space – is in
  [its changelog](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md), with what to look at in spaces there are. A server
  with accounts of its own (`[kernoid]`) updates its tables at the start; the way back is the backup.
- The types of kernoid's crates are those of 0.14: a program that names them itself moves to 0.14 together with this version.
- **Files that can run scripts are not shown to guests on a server with accounts of its own**, `guest_files = "show"` or not:
  HTML, SVG and other XML are given only by links that allow downloading, or with `guest_files = "download"`.
- A guest link is recognised by its identity and its secret.
- **A document is not deleted for good while changes about it are not shown yet**, unless somebody confirms it: they are shown
  the devices, the number of changes and the day, as a lock may be among them. So it is when a person is removed with their
  documents purged. All other documents are deleted as ever. In the API it is `409` with `held_back`, and its `code` is sent as
  `confirmed`. Rules put no such document into the bin.
- A server that erases an account takes the person out at once and purges their documents but for such ones; kernoid names the
  erasure as held back until then. An administrator sees what it waits for at `GET /erasures` and can confirm it. A space nobody
  is in any more is removed when everything in it is shown, or that is confirmed.
- Every crate has the text of its licence in its package.
- For programs built on the crates: `AppError::HeldBack`, `SpaceInfo::held_back`, `Workspace::purge_confirmed`,
  `Leaving::EraseConfirmed`, a field `despite` of `SpaceEvent::Purged`, and in `aktujo-server` `Left::waiting`, `Left::until`,
  `Organisation::erasures_waiting` and `erase_confirmed`; `make_link` takes `LinkTerms` and, like `guest`, `guest_file` and
  `guest_original`, the `SpaceRules` in force – `SpaceRules::none()` where nobody administers, `Organisation::link_rules` on a
  server –, and there are `AppError::LinkRefused`, `Workspace::guest_space` and `aktujo_api::LinkRules`.

### Fixed

- **A server that lost its database ends with an error**, so that systemd starts it again. When the database did not answer for
  40 seconds, such as on a machine whose disk was very busy, or another process had taken it, the server ended as if it had been
  told to, and the NixOS module left it off. Started again, it waits for the database and goes on. A program built on
  `aktujo-server` gets `ServerError::Lost` from `Server::serve` and `serve_app`, and has to end with an error itself.
- The terminal shows what there is to choose from while it is typed: the kinds, the folders a document is in, the watched
  folders, how kinds are edited and what became of the last line, and what the first start asks for. The input hid it.

## [0.11.2] – 2027-01-01

Guest links to view show PDFs and pictures only, and backups on NixOS. A data folder stays as it is: replace the program and
start it.

### Added

- **Backups on NixOS** (`services.aktujo.backup`): every night, while the server runs, encrypted to another machine with
  restic, the key to a place of its own, and `aktujo-restore` for the way back
  ([how to](https://aktujo.dev/server.html#on-nixos)).
- **aktujo as a virtual machine of uflosc**: `lib.machine` of the flake makes the image and the system for updates
  ([how to](https://aktujo.dev/server.html#on-uflosc)). Tested on x86-64 with uflosc 0.2.0, which is also the first time the
  program for NixOS ran there.

### Changed

- **A guest link that does not allow downloading shows PDFs and pictures** (PNG, JPEG, WebP, GIF). Any other file is named
  there, with a note in the guest's language, but not given (`403`). For text, sound and everything else, make a link that
  allows downloading.

## [0.11.1] – 2026-12-31

A module for NixOS, and kernoid 0.13.3. A data folder stays as it is: replace the program and start it.

### Added

- **On NixOS**: a flake with the program for x86-64 and ARM64 and the module `services.aktujo`, a server whose people sign in
  at a kernoid or another OpenID provider. Its secrets come from files and stay out of the Nix store.
  [How to](https://aktujo.dev/server.html#on-nixos), with an example for backups. Tried on ARM64; the program for x86-64 is
  only evaluated so far (OPEN).

### Changed

- aktujo builds on kernoid 0.13.3.

### Fixed

- A program built on `aktujo-service` that opened several archives at the same moment, as its first, could fail with “PRAGMA
  key requires a key of one or more characters”. The archives were not harmed.

### Security

- js-yaml 4.3.3 in the tools the web app is built with (GHSA-2xrw-5p2q-h55j); it is not in the web app.

## [0.11.0] – 2026-12-30

On kernoid 0.13.2, and the server ends in order. A data folder stays as it is: replace the program and start it.

Upgrading a server with accounts of its own (`[kernoid]`): stop the old one first, as always; its tables are updated at the
start, and the way back is the backup. What changes in kernoid itself – SAML and SCIM above all – is in
[its changelog](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md).

### Added

- `Syncer::stop`, `Worker::stop` and `Watcher::stop` in `aktujo-service`, `Background::stop` in `aktujo-api`: end what runs in
  the background and wait until it has.

### Changed

- aktujo builds on kernoid 0.13.2.
- `Syncer`, `Worker` and `Watcher`, dropped where a runtime of tokio runs, are only told to stop; whoever has to wait for them
  calls `stop`. Dropped anywhere else they are waited for as before.

### Fixed

- Whoever asked for something of an organisation in the moment it was deleted could get an error instead of the answer
  that it is not there.
- A program built on `aktujo-server` could hang at its end: where its runtime ended while a connection still held an
  organisation, the runtime waited for the thread that synchronises, and that thread for the runtime.

## [0.10.0] – 2026-12-28

A change costs the same however many documents a space has, and a document can be added that nobody has to read. The data
stays as it is: replace the program and start it.

### Added

- **A document nobody has to read**: `POST …/documents?…&read=false`, `Adding::skip_reading` in `aktujo-service`. For what says
  nothing that is not elsewhere, as a single part cut out of a document that was read. Its text is not read, on no
  device and in no version; it is found by its title, kind and fields, and its state is `skipped`. *Read again* has it
  read after all. Without the parameter everything is read, as before. An aktujo of 0.9 in the same space does not know
  of it and reads the document.

### Changed

- **Large spaces: a change costs the same however many documents there are.** After each change the relay was asked about
  every document of the space, and everybody else waited for it. Now what is written goes to the relay with the change, as
  before, and nothing is asked after it. On a server with 5,000 documents in a space a new title takes 26 ms instead of
  4.4 s, a new document 0.1 s instead of 5.3 s.
- **What others wrote comes once a minute**, no longer with one's own changes as well. It is asked for while the
  workspace is free, and taken in by steps, so that nobody waits for the relay.
- `Syncer::written`, for programs on `aktujo-service` or `aktujo-server`: call it after a change to a document in place of
  `Syncer::wake`, which asks about all documents.
- For programs on `aktujo-service`: `Adding` has a new public field, `skip_reading`; whoever writes the struct out names it.

### Fixed

- The packages for Linux on x86-64 start on Debian 13 and Ubuntu 24.04 again: those of 0.9.0 ask for a newer C library.
- `aktujo licenses` and `licenses.txt` name SQLCipher, LibTomCrypt and OpenSSL, too, which are in the program.

## [0.9.0] – 2026-12-28

A file that takes too much memory or time no longer stops the program, a server that was replaced writes nothing more, and
the programs bring the licences of what is in them. On kernoid 0.12. **Update servers soon** (Security), and read
*Upgrading* before.

### Security

- A file that takes too much memory or time no longer takes the program with it, and no longer keeps other documents from
  being read: files are read and drawn in a process of their own, with limits. Every version up to 0.8.0 is affected:
  whoever may add documents to a space could stop a server. Update servers soon. What remains on phones, in apps,
  on macOS and on Windows is in [Build it in](docs/embedding.md#files-you-did-not-make).
- `rustix` 1.1.6 for RUSTSEC-2026-0486.
- With kernoid 0.12, on a server with accounts of its own (`[kernoid]`): a login whose answer goes to a program on the
  person's device is confirmed by the person; a new password ends the logins of apps and removes app passwords, unless the
  person keeps them; deactivating an account ends its logins of apps for good. A server with `[provider]` checks that an
  answer comes from the provider it asked (RFC 9207). All of it is in
  [kernoid's changelog](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md).

### Added

- `Workspace::add_persons` (`aktujo-service`) and `Organisation::add_all` (`aktujo-server`) add many persons or accounts to
  a space at once: all or none, every one that is refused is named with why, and the space is folded once instead of
  several times for each.
- `Organisation::members` lists everyone in a space with the account they are, in one call.
- `aktujo_service::work_apart()`, to be called first in `main` by programs built on `aktujo-service` or `aktujo-server`.
- A document that takes long to read is read after the others, which no longer wait for it. In a server no organisation takes
  all places for reading and drawing.
- The memory for reading and drawing follows that of the machine or the container (Linux) or the Mac; a server says at its
  start if there is too little.
- `aktujo_scan::improve_files` improves long documents one page at a time; `Pure::extract_with` tells after each page, and
  does not copy a PDF handed over as a `Vec`.
- A document that could not be read is read once more when somebody asks for it: “Read again” in the web app, `r` in
  the terminal, `POST …/documents/{document}/read`, `Workspace::read_again`.
- `Program::without_own_spaces` (`aktujo-server`): in a program built on the server, only administrators of the organisation
  and the program itself found spaces. `POST /spaces` answers `403` to everyone else, and the web app does not offer it.
  aktujo itself stays as it is: everyone may.
- `GET /status` says in `may_found` whether whoever asks may found spaces.
- The licences of what others made and is in the program: `aktujo licenses` prints them, the archives have them in
  `licenses.txt`, and the web app leads to its own from the settings.
- `Program::brand` (`aktujo-server`): the name, logo, icon and accent colour of a program built on the server, in place of
  kernoid's where people sign in, on the page of their account and in mail.
- A container image of the server for x86-64 and ARM64, `ghcr.io/aktujo/aktujo`, with a compose file in `deploy/`: a user
  without rights, a file system that is only read, and the licences of everything in it
  ([In a container](docs/server.md#in-a-container)).

### Changed

- `aktujo_server::ServerError` has `NotAdded`, and `aktujo_api::StatusView` has `may_found`.
- A server that lost its database to another process, because it slept or was cut off, is refused at its next write to
  aktujo's tables and its spaces, however late that is, and stops. Every change to the database now also looks at the
  server's lease, in the same transaction.
- A server checks a new record of a space's roster once and goes on from there, instead of reading and checking all of the
  roster again after every person added or removed.
- `serde` 1.0.230, as 1.0.229 was yanked.
- The API's description (`api/openapi.json`) is under MIT, so that every client may generate code from it, and says so in
  `info.license`; the documentation's text is under CC BY 4.0.
- Fewer packages from outside: errors of the command line with kernoid's `error` in place of `anyhow`, dates and amounts
  read without `regex`, and neither `futures-executor` nor `@tsconfig/svelte`. What stays has its reason in
  `dependencies.toml`.
- On kernoid 0.12, which also takes the place of four more packages: `kernoid-embed` of `rust-embed`, `kernoid-codec` of
  `miniz_oxide`, `kernoid-runtime` of `ipnet`, and `@kernoid/sdk` of `openapi-fetch` in the web app. PDFs of improved scans
  are as small as before.
- A file of the web app that another version had is answered with `404`, no longer with the app's page, and a browser
  that has a file already gets `304`.
- `http.trusted_proxies` refuses an IPv4 address with a leading zero (`010.0.0.0/8`), and a network of IPv4 written in
  IPv6 (`::ffff:10.0.0.0/104`) holds its IPv4 addresses.
- A server starts without the certificates of the authorities; what needs HTTPS then fails.

### Upgrading

For those who run a server:

- **Back up, and stop the old server before the new one starts.** The way back to 0.8 is the backup. The tables are
  updated at the first start.
- With `[kernoid]`: if people logged in to the server with apps, end those logins once, as
  [Server](docs/server.md#updating) says: who took one before keeps it otherwise.
- With `[provider]` at a **Keycloak** (since 23): the client's *Exclude Issuer From Authentication Response* has to be off, or
  logins are refused.

For those who build on the crates:

- The types of kernoid's crates are those of 0.12: a program that names them itself moves to 0.12 together with this version.
- `aktujo_web::answer` takes the request's headers; `aktujo_web::WEB_APP` has the files.
- Without `aktujo_service::work_apart()` first in `main`, `Reader::builtin()` is an error and `aktujo-server` does not start.
  Tests say `Reader::in_process()` and `Program::in_process()`.
- `aktujo_scan::render` returns a `Result`; `ScanError` has `TooLarge`, and `AppError` has `Busy` (the API answers `503`).
- `aktujo_service::VersionFile` is made with `VersionFile::new(name, media_type, bytes)`.

### Fixed

- A document at which the program ended three times while reading it is not read again at the next start.
- A page that cannot be drawn stays unread; the other pages of the document are read.
- Improving a long PDF holds one page in memory, not all of them.
- OCR of a long scan no longer takes more memory with every page, about 10 MB for each line of a new width: a server of
  2 GiB refused scans from 5 pages on. The text is the same as before.
- On macOS a file that takes its memory in small pieces is stopped as well; before, the limit held for large
  pieces only. The same is there for Windows, not tried yet.
- A file is in memory once while it is read, not twice.
- A file for which there was too little memory is no longer reported as damaged, nor one that the reader does not get
  through (`ExtractError::Memory`).
- Suggestions no longer stop with a crash at a text whose amounts are written with digits of other scripts (`12,٥0 €`):
  dates and amounts are read from the digits 0 to 9 only.

## [0.8.0] – 2026-12-26

Large spaces stay fast, many documents change at once, and other programs can be built on the server. On kernoid 0.11,
with the crates named and cut as in every falkOSS project. For those who run aktujo the commands, the data folder and the
events stay as they are, and the API only grows; only a server's log filter may need a new name (below). **Upgrading a
program that builds on the crates:**

| Up to 0.7.0 | From 0.8.0 |
|---|---|
| `aktujo-sdk`: `aktujo_sdk::…` | `aktujo-service`: `aktujo_service::…`, the features as before |
| `aktujo-locales`: `aktujo_locales::…`, `locales/<language>.json` | `aktujo-i18n`: `aktujo_i18n::…`, the files as before |
| `aktujo-doc`: `aktujo_doc::…` | `aktujo-core`, module `doc`: `aktujo_core::doc::…` |
| `aktujo_doc::{Audience, Owner}` | `aktujo_core::{Audience, Owner}`, as before; `doc` does not repeat them |
| `kernoid-base`, `kernoid-config` beside aktujo's crates | `kernoid-core`, `kernoid-runtime` ([kernoid's changelog](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md)): their types are others than those of kernoid 0.10, so both move at once |
| `aktujo_server`: `kernoid_config::log::{FilterError, InitError}` in `ServerError` | `kernoid_runtime::logging::{FilterError, InitError}`; `SettingsError` has `Kernoid` beside `Read` |

### Added

- Many documents changed at once, all of them or none: `POST /spaces/{space}/changes` (at a server at most 200 changes)
  and `Workspace::change` – title, kind, fields, audience, owner, folders, bin.
- Parts of a file: the files of versions and of guest links answer `Range` (one range) and carry their hash as `ETag`;
  `Workspace::original_range`.
- Other programs built on the server: `aktujo_server::Program` with tables, jobs, holders of personal data, a reader and
  a web app of their own; `Server::router_with`, `Caller`, `run_with` and `Reader::with_recogniser`
  ([Embedding](docs/embedding.md)).

### Changed

- After a change only what was written is folded again, not the whole space: a change takes as long in a space with 2,000
  documents as with 50.
- `aktujo-doc` is now the module `doc` of `aktujo-core`. `aktujo-core` takes `kernoid-core` with its feature `log`.
- `aktujo-locales` is now `aktujo-i18n`.
- `aktujo-sdk` is now `aktujo-service`.
- On kernoid 0.11: `kernoid-core` in place of `kernoid-base`; `kernoid-runtime` for the command line, the settings, the
  logs and the HTTP listener. `aktujo-api` no longer takes `kernoid-config`.
- Lines the server logs about its listener have the target `kernoid_runtime::serve`, before `kernoid_config::serve`: a
  filter that names it (`log.filter`, `RUST_LOG`) has to be changed.
- For those who work on aktujo: the tests take their relay from `kernoid-relay`, feature `testing`; the crate
  `aktujo-test-relay` is gone, and `KERNOID_TEST_RELAY` replaces `AKTUJO_TEST_RELAY`.

[Unreleased]: https://github.com/aktujo/aktujo/compare/v0.12.0...HEAD
[0.12.0]: https://github.com/aktujo/aktujo/compare/v0.11.2...v0.12.0
[0.11.2]: https://github.com/aktujo/aktujo/compare/v0.11.1...v0.11.2
[0.11.1]: https://github.com/aktujo/aktujo/compare/v0.11.0...v0.11.1
[0.11.0]: https://github.com/aktujo/aktujo/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/aktujo/aktujo/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/aktujo/aktujo/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/aktujo/aktujo/compare/v0.7.0...v0.8.0
