<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Changelog

What changes from release to release, for those who run aktujo and those who build on it. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org) –
before 1.0, a minor version (0.8) may change the API and the crates, and says how to upgrade here. Releases up to 0.7.0
are on [GitHub](https://github.com/aktujo/aktujo/releases).

## [Unreleased]

### Security

- A file that takes too much memory or time no longer takes the program with it, and no longer keeps other documents from
  being read: files are read and drawn in a process of their own, with limits. Every version up to 0.8.0 is affected:
  whoever may add documents to a space could stop a server. Update servers soon. What remains on phones, in apps,
  on macOS and on Windows is in [Build it in](docs/embedding.md#files-you-did-not-make).
- `rustix` 1.1.6 for RUSTSEC-2026-0486.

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

### Upgrading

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

[Unreleased]: https://github.com/aktujo/aktujo/compare/v0.8.0...HEAD
[0.8.0]: https://github.com/aktujo/aktujo/compare/v0.7.0...v0.8.0
