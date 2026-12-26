# aktujo-service

A person's archive on a device – the workspace every interface of aktujo uses, and the apps: a data folder with an
encrypted database (SQLCipher) and sealed originals, the key in the key store of the system or in a file; spaces,
documents with versions, kinds and fields, folders, the bin; owners, audiences, groups, roles and rights; locks, lock
and retention rules, purging; guest links; reading in the background and search; sync and sharing through a relay
(a [kernoid](https://kernoid.org)), invitations and recovery; catalogs of templates, watched folders, export and
import.

```rust
use aktujo_service::{NewFile, Owner, SystemKeys, Workspace};

let mut workspace = Workspace::open(&folder, &SystemKeys)?;
let space = workspace.found_space("Home")?;
let added = workspace.add_document(&space, NewFile { name: "lease.pdf", media_type: "application/pdf", bytes: &pdf })?;
let flat = workspace.make_folder(&space, "Flat", Owner::Space, None)?;
workspace.file(&space, &added.document, &flat)?;
```

| Feature | What |
|---|---|
| `system-keys` (default) | `SystemKeys`: the key in the key store of the operating system; leave it out where the program keeps the key itself (the apps on iOS and Android) |
| `scan` | improving scans and photos (`aktujo-scan`): turned, cropped, straightened, grey, black and white |
| `ocr` | OCR in Rust, the models built in: the crates `aktujo-extract-det` and `aktujo-extract-latin` (Apache-2.0, from aktujo/models); implies `scan` |

Without features it reads the text layer of PDFs. Every crate it depends on is under a permissive licence.

Part of [aktujo](https://github.com/aktujo/aktujo). The design is in
[RFC 0004](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0004-archive-0.1.md),
[RFC 0006](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0006-apps-and-sdk.md) and
[RFC 0012](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0012-on-kernoid.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-service) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo – its API, web app, terminal interface and command line – is
AGPL-3.0-or-later.
