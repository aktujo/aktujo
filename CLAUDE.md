# CLAUDE.md – aktujo

Rules for working in this repository. This file is public: nothing personal goes here.

## What this is

aktujo – your documents, kept safe – end to end. A falkOSS project for the whole life of a
document – capture (upload, scan, later the phone camera), improve (perspective, crop, black and white), read (text
layer, OCR, e-invoices), label, version, keep, find, share, workflows (A approves, B signs) with an audit log, sign – on a **core** of libraries others build in (originals by hash on
any storage, an event log with sync, end-to-end encryption, relay). It runs from one computer to Kubernetes
(PostgreSQL, S3, an operator). Why aktujo exists is in the whitepaper
(`aktujo/whitepaper`), what is planned in `docs/roadmap.md`.

- **Licences:** on kernoid's foundation (`kernoid-core`, `-blob`, `-codec`, `-crypt`, `-spaces`, `-search`, `-http`
  from crates.io, MIT – `docs/rfc/0012-on-kernoid.md`), the document crates
  (`aktujo-extract`, `-rules`, `-scan`) MIT, and so are the domain (`aktujo-core`) and the workspace
  (`aktujo-service`), which the apps in `aktujo/apps` build on (`docs/rfc/0006-apps-and-sdk.md`); the program (API, TUI,
  command line, web) AGPL-3.0-or-later, the texts (`aktujo-i18n`) MIT. **Every crate is on crates.io**, the program
  too (job `crates` of release.yml); the OCR models are
  crates of `aktujo/models` (Apache-2.0).
- **Pure:** aktujo refers to no other program or protocol and has nothing built in for one trade – no kinds of
  document, no rules, no fields of their own. Kinds and rules are data of a space (`docs/rfc/0005-pure-core.md`);
  templates live in the repository `aktujo/catalog`, specialisations in the programs that build aktujo in.
- The architecture is `docs/rfc/0001-architecture.md`; a decision that changes it gets a new document in `docs/rfc/`.

## Layout

| Path | What |
|---|---|
| kernoid's foundation | from crates.io, MIT (`docs/rfc/0012-on-kernoid.md`): `kernoid-core` (canonical JSON, hashes, space identities, root objects; feature `log`: events, hybrid logical clocks, chains), `-blob` (originals by hash: memory, folder, S3; streamed, ranges, async), `-crypt` (persons, devices, roster, stream keys, invitations, recovery codes; features `password`: Argon2id, `keystore`: the system's key store, `secret`: comparing and hashing secrets), `-codec` (hex, percent-encoding, deflate, ZIP), `-markup` (escaping), `-search` (an index in SQLite's FTS5: words folded and stemmed, a query language, excerpts), `-http` (an HTTP client on rustls), `-spaces` (spaces of streams: `Streams` – founded on the device, published to a relay later, an outbox for what is written offline; `Store` in SQLite, feature `sqlcipher`; settings and `Store::connection` for tables of a program's own); aktujo's labels are `aktujo_core::CRYPT_DOMAIN`. What a program needs to run is `kernoid-runtime` (MIT; features `cli`: the command line, `serve`: the HTTP listener, `read`: settings, `logging`, `error`: any error with context), for the program, the API and the server – never `aktujo-service`; the server also takes `kernoid-config` (AGPL), kernoid's own settings. A relay is the program `kernoid-relay` or a kernoid with `[services] relay = true`. **Before writing a helper, look whether kernoid has it**; what stays aktujo's own, and why, is in RFC 0012, section 9 |
| `crates/aktujo-extract` | documents, MIT: text with positions from PDFs and images; backends `pure` (hayro, PP-OCR on tract; default) and `external` (pdftotext, Tesseract); `layer` is `pure` without OCR; `serde` keeps what was read as JSON; `Options::region` reads a part of each page, `Pure::read_picture` a picture at hand |
| `crates/aktujo-rules` | documents, MIT: the kind and the fields from the text, as suggestions – the mechanism only: words, labels and ways come from the kinds; programs add code behind `Recogniser`; ways by position too (`tallest`, `within`, areas in thousandths – `aktujo_core::doc::Area`); no I/O |
| `crates/aktujo-scan` | documents, MIT: improving scans and photos – pages of a PDF or an image, the sheet in a photo found (`find_corners`, `perspective.rs`) and its perspective corrected (`unwarp`), turned, cropped, straightened, grey or black and white, written as an image or a PDF (written by hand, no PDF crate); `Document` opens a file once for many pages, `Region` a part of one; no I/O; `aktujo-extract`'s `pure` straightens with it |
| `crates/aktujo-core` | MIT: the domain – types and rules, no I/O; `doc`: documents as events – versions, fields suggested and confirmed, owner and audience, locks (revisions fixed by a frontier, `from_log_checked`), and kinds as data of a space (`kind_defined`, `kind_removed`); `CRYPT_DOMAIN`, aktujo's labels for kernoid's crypt; the events of the space, folder, group, person and link streams; `access.rs`: rights, roles, owners, audiences, settings, lock and retention rules |
| `crates/aktujo-service` | MIT: the workspace – every command and query; the **only** layer the interfaces and the apps use, permissive all the way down (CI checks it) – a data folder (format 3; SQLCipher database, originals sealed by kernoid with their stream's key, the key in the operating system's key store), spaces of streams (the space stream: name, kinds; one stream per document, below it; `original_kept` names an original's parts), documents, sync and sharing (invitations for another device or another person), access (`access.rs`: rights at an event's time; `sharing.rs`: roles, settings, names, groups, owners, audiences carried out as links, guest links; `folders.rs`; `changing.rs`: changes of documents, one or many at once, checked before anything is written; `locks.rs`: locks, lock rules, retention, purging, persons leaving; `guests.rs`: what a guest link shows), reading and synchronising in the background (`Worker`, `Syncer`; event `document_read`), search (`search.rs`: kernoid's index beside the core's tables, filters); feature `ocr` builds the OCR models in (the crates `aktujo-extract-det` and `-latin` of `aktujo/models`, Apache-2.0) and turns on `scan` (improving, `improving.rs`); catalogs of templates (`catalog.rs`: sources, fetching, plan and apply with a three-way merge); files read and drawn in a process of their own with limits (`apart.rs`: `work_apart()` first in `main` – every program that reads files of others calls it); watched folders (`Watcher`, `watching.rs`, subfolders if asked); export of a space to a folder or a ZIP, ZIP64 beyond 4 GiB (`exporting.rs`), read back in as a new space (`importing.rs`); the key in a file where there is no key store (`FileKeys`) |
| `crates/aktujo-api` | HTTP/JSON with axum, described in OpenAPI by utoipa (`routes`; `access.rs` for folders, roles, groups, locks, rules, links; `serve` takes the app with the web app around it); answers only `localhost` and changes only for its own pages; `guests.rs`: the pages of guest links, without scripts, on an address of their own (`serve_guests`) |
| `crates/aktujo-web` | the web app built in (`around(router)`; `answer(base, path)` below a path): `pnpm build` puts it into `crates/aktujo-web/web` (ignored by git, published with the crate); a policy that loads nothing from elsewhere |
| `crates/aktujo-tui` | the terminal interface (ratatui) – keyboard and mouse; language from the environment |
| `crates/aktujo-i18n` | MIT: the texts of the web app and the terminal interface, and of the guests' pages where they are translated (`guest.…`), `locales/<language>.json` (English, German); a new key goes into every file; the apps keep their own |
| `crates/aktujo-server` | AGPL: the server mode (`docs/rfc/0011-servers-and-accounts.md`) – `server.toml`, accounts of its own (`[kernoid]`, PostgreSQL) or at an OpenID provider (`[provider]`, a folder with SQLite), organisations (a tenant, a node, a workspace each), accounts and the persons they are, the API below `/aktujo/api/v1` for whoever is signed in, guest links with limits, erasing and exporting an account; other programs are built on it (`Program`, `Caller`); not in `aktujo-minimal` |
| `crates/aktujo` | the command line: `serve` (`--guests <address>` for guest links, `--config server.toml` for the server mode), `set-up` (a server's first organisation), `tui` (both `--data`, `--memory`, `--key-file`), `openapi`, `spaces`, `templates`, `export`, `import`; features `ocr` and `server` on by default – without them, `aktujo-minimal` |
| `web/` | the web app: Vite, Svelte 5, TypeScript; types from `api/openapi.json` (openapi-typescript, `@kernoid/sdk/openapi`) |
| `api/openapi.json` | generated by `aktujo openapi`; CI checks it matches the code |
| `docs/` | aktujo.dev – Jekyll, Just the Docs, published by GitHub Actions: install, building it in (`embedding.md`), the API, RFCs |
| `flake.nix`, `nix/` | for NixOS (`docs/server.md`, "On NixOS"): the program, the module `services.aktujo` with its backup (`backup.nix`), a machine of uflosc (`machine.nix`, `lib.machine`), and tests in virtual machines, with a kernoid (`checks.<system>.nixos`; `uflosc`, which needs KVM inside KVM); after a change of `web/pnpm-lock.yaml` a new hash in `nix/package.nix`, and with kernoid's crates its input in `flake.nix` |
| `scripts/` | `make-ocr-samples.sh`, `check-age.py`, `check-editions.sh` (CI: both builds share a data folder) |

## Principles

- **Everything included:** one edition, every feature free; no paid tiers, licence keys or unlocks.
- **No telemetry.** Only connections that are technically needed or that users start themselves.
- **The core knows no documents:** crates of the core never depend on the document crates or the program; the
  document crates (`docs/rfc/0002-documents.md`) depend on the core, never on the program.
- **One workspace, many interfaces:** TUI, API, CLI and the apps go through `aktujo-service`; the web app only through the
  API.

## Licences

- The core, the document crates, `aktujo-core`, `aktujo-service` and `aktujo-i18n` MIT, everything else **AGPL-3.0-or-later** – an SPDX header in every own source file and `Cargo.toml`;
  REUSE checked in CI.
- `api/openapi.json`: **MIT**, in `REUSE.toml` and its own `info.license`, so that every client may generate code from it; the
  text of `docs/`: **CC BY 4.0**, free to move into whitepapers and specifications.
- `docs/assets/` and `web/public/favicon.svg` are copies from `aktujo/brand` under CC BY-ND 4.0 – update them by copying, never edit them here.
- Code taken over from elsewhere keeps its licence and names its origin.
- What the programs and the web app bring along of others' licences is collected by `scripts/licenses.py` after `licenses.toml`:
  run it after changing a dependency. The script is kernoid's – changes belong there, then copy it.

## Rules

- English in code, docs and commits; commits signed off (`git commit -s`).
- No personal data in tracked files (names, paths like `/Users/…`, hostnames, keys).
- Claims need a source; unverified statements are marked **OPEN**.
- No externally loaded fonts or scripts in anything web-based.
- Own code first (falkoss/starterpack, `docs/practices.md`): what comes from outside the falkOSS stack stands in
  `dependencies.toml` with its reason; `OPEN:` begins the reason of what is still to be replaced.
- Dependencies exact in the lock files, as ranges in `Cargo.toml`, at least 14 days old (CONTRIBUTING.md; aktujo's own crates of `aktujo/models` and kernoid's foundation excepted); Rust
  edition 2024, the toolchain in `rust-toolchain.toml`; TypeScript 6 until Svelte supports 7, Node 26, pnpm.
- After changing the API: `cargo run -q -- openapi > api/openapi.json` and `pnpm --dir web api`.

## Checks

```sh
cargo fmt --check && cargo clippy --all-targets --all-features && cargo test --all-features && cargo deny check
(cd web && pnpm check && pnpm build)
python3 scripts/licenses.py --check   # after the build of web/: the licences the programs and the web app bring along
```

The tests of syncing (`crates/aktujo-service/tests/sync.rs`, the API's and the terminal's) start kernoid's relay
themselves, in memory (`kernoid-relay`, feature `testing` – AGPL, only ever a development dependency). To run them against
a kernoid, open for founding, give its address in `KERNOID_TEST_RELAY` (`https://…/relay/aktujo`).
