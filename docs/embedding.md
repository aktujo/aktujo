---
title: Build it in
nav_order: 4
---

# Build aktujo into your program

The libraries of aktujo are MIT and on crates.io. Take what you need – each crate stands on its own above the ones it
depends on. They are built on the foundation of [kernoid](https://kernoid.dev) (`kernoid-core`, `-blob`,
`-crypt`, MIT, on crates.io – [RFC 0012](rfc/0012-on-kernoid.md)):

| Crate | For |
|---|---|
| [`kernoid-blob`](https://docs.rs/kernoid-blob) (kernoid's) | originals by their SHA-256 hash, in memory, in a folder or in S3 (features `object`, `s3`) |
| [`aktujo-extract`](https://docs.rs/aktujo-extract) | text with its position from PDFs and images: the text layer, OCR in Rust (`pure`) or by poppler and Tesseract (`external`) |
| [`aktujo-scan`](https://docs.rs/aktujo-scan) | pages of a PDF or an image as pictures: the sheet in a photo found and its perspective corrected, turned, cropped, straightened, grey or black and white, written as an image or a PDF |
| [`aktujo-rules`](https://docs.rs/aktujo-rules) | the kind and the fields of a document from its text, as suggestions – from kinds as data, plus your own code |
| [`aktujo-core`](https://docs.rs/aktujo-core) | the domain of the archive, no I/O: documents as events (`doc`) – versions, kinds as data, fields suggested and confirmed, owners, audiences and locks –, folders, groups, roles and rights |
| [`aktujo-service`](https://docs.rs/aktujo-service) | a whole archive on a device – what the program and the apps use: an encrypted data folder, spaces, documents, reading, search, sync, export ([RFC 0006](rfc/0006-apps-and-sdk.md)) |
| [`kernoid-core`](https://docs.rs/kernoid-core), [`-blob`](https://docs.rs/kernoid-blob), [`-crypt`](https://docs.rs/kernoid-crypt), [`-spaces`](https://docs.rs/kernoid-spaces), [`-search`](https://docs.rs/kernoid-search) (kernoid's, [RFC 0012](rfc/0012-on-kernoid.md)) | the foundation: originals by hash, an event log with hybrid logical clocks (`kernoid-core`, feature `log`), persons, devices and keys, end-to-end encryption, spaces of streams in SQLite, offline first, sync through a kernoid relay, full-text search |

The OCR models are crates of [aktujo/models](https://github.com/aktujo/models) (Apache-2.0):
[`aktujo-extract-det`](https://docs.rs/aktujo-extract-det) finds where text stands,
[`aktujo-extract-latin`](https://docs.rs/aktujo-extract-latin) reads Latin script.

The program aktujo – [`aktujo`](https://docs.rs/aktujo), [`aktujo-api`](https://docs.rs/aktujo-api),
[`aktujo-web`](https://docs.rs/aktujo-web), [`aktujo-tui`](https://docs.rs/aktujo-tui),
[`aktujo-server`](https://docs.rs/aktujo-server) (AGPL) and the texts of its
interfaces, [`aktujo-i18n`](https://docs.rs/aktujo-i18n) (MIT) – is built on the same crates; nothing of it is
needed to use them.

These are all of aktujo's crates. A crate named `aktujo-…` on crates.io that is not listed here is not aktujo's. aktujo has no kinds of
documents of its own – your program brings its kinds, as data or as code.

## Originals by their hash

A program that keeps files under names of its own (a UUID in a database, say) keeps the hash instead: the same bytes
are kept once, and damaged bytes are noticed on every read.

```rust
use kernoid_blob::{Blobs, ObjectBlobs, S3Config};

let blobs = ObjectBlobs::s3(&S3Config {
    bucket: "music".into(),
    region: "garage".into(),
    endpoint: Some("http://garage:3900".into()),
    access_key_id,
    secret_access_key,
    allow_http: true,
}, "organisation-1")?;

let hash = blobs.put(&pdf)?;                       // store `hash.to_string()` in your table
let bytes = blobs.get(&hash)?.expect("stored");     // checked against the hash
let part = blobs.get_range(&hash, 0..65_536)?;     // a byte range, e.g. for HTTP `Range`
let length = blobs.size(&hash)?;
blobs.remove(&hash)?;                              // when nothing refers to it any more
```

`ObjectBlobs::new(store, prefix)` takes any `Arc<dyn kernoid_blob::objects::Objects>` you have already, and
`FolderBlobs::open(folder)` keeps the originals in a folder. The trait `Blobs` is synchronous; `ObjectBlobs` runs
each call on a small runtime of its own, so it works from a plain thread and from inside tokio alike – in an async
handler, call it in `tokio::task::spawn_blocking` as you would any blocking I/O.

Long originals – recordings, whole books – are never held in memory:

```rust
let hash = blobs.put_reader(&mut upload)?;                 // any `Read`, written in parts of 8 MiB
let mut reader = blobs.open(&hash)?.expect("stored");      // checked as it is read: fails at its end if damaged
let part = blobs.open_range(&hash, 0..65_536)?;            // a byte range as a reader
```

A server keeps one `ObjectBlobs` and one area per organisation, sharing its connections and runtime, and answers
from async code without blocking a thread:

```rust
let shared = ObjectBlobs::with_handle(store, "", tokio::runtime::Handle::current()); // or ObjectBlobs::new
let music = shared.with_prefix(&organisation.to_string());

let hash = music.put_async(body_bytes).await?;             // `Bytes`, not copied
let (size, parts) = music.stream(&hash, Some(0..1_048_576)).await?.expect("stored");
let body = axum::body::Body::from_stream(parts);           // parts of `Bytes`, read on the store's runtime
```

`get_async`, `size_async` and `remove_async` are there too. A stream of a whole original ends with an error if the
bytes do not have their hash; a range cannot be checked.

What refers to an original is your program's concern: the store keeps no count of references, so remove an original
only when no row refers to its hash any more.

## Text from PDFs and images

```rust
use aktujo_extract::{Extractor, Options, Pure};

let extractor = Pure::new();                       // text layers only
let extraction = extractor.extract(&pdf, "application/pdf", &Options { max_pages: 1, ..Options::default() })?;
for line in &extraction.pages[0].lines {
    // the box in fractions of the page, y from the top
    println!("{:.2} {:.2} {}", line.x0, line.y0, line.text);
}
```

- **OCR in Rust:** `Pure::with_models(Models { detection, recognition, dictionary })` with PaddleOCR's PP-OCR models
  as ONNX (Apache-2.0). The models are data your program brings; the ones aktujo is tested with are the crates
  `aktujo-extract-det` and `aktujo-extract-latin`: `Models { detection: aktujo_extract_det::MODEL, recognition:
  aktujo_extract_latin::MODEL, dictionary: aktujo_extract_latin::DICT }`.
- **OCR by external programs:** `External::detect()` (feature `external`) uses `pdftotext`, `pdftoppm` and
  Tesseract where they are installed; `Options::languages` and `Options::layout` (Tesseract's page segmentation: `11`
  for sparse text such as the headers of sheet music) apply to it.
- `Options::min_words`: a page of a PDF with fewer words than this is read by OCR instead; `0` never does.
- `Options::region`: only a part of each page – the header of a part of sheet music. Lines outside it are left out,
  `min_words` counts the words within it, and OCR reads only this part (`pure`, and `external` for PDFs, which renders
  only the part with `pdftoppm`); the lines stay in fractions of the whole page.
- `abilities()` tells what a backend can do on this machine.

```rust
// Every page of a PDF of 400 pages: the text layer, and the top fifth of a scanned page by OCR.
let header = Options { max_pages: 400, region: Some(Region::top(0.2)), ..Options::default() };
let lines = extractor.extract(&pdf, "application/pdf", &header)?;
```

A picture already at hand – a page rendered, a photo – is read by `Pure::read_picture(&image, &options)`. To render
many pages of one PDF, or a part of one, open it once:

```rust
let document = aktujo_scan::Document::open(&pdf, "application/pdf")?;   // read once
for index in 0..document.len() {
    let top = document.region(index, aktujo_scan::Region::top(0.2), 250.0)?;   // a picture of the part
    let read = pure.read_picture(&top.image, &Options::default())?;
}
```

## Kinds, fields and your own rules

A kind is data: its fields, the words that speak for it and the ways to find each field. Write your kinds as JSON
(the format of `aktujo_core::doc::Kind`, the templates of [aktujo/catalog](https://github.com/aktujo/catalog) are
examples) and let `Rules` read them:

```rust
use aktujo_rules::{Chain, Recogniser, Rules};

let kinds: Vec<aktujo_core::doc::Kind> = serde_json::from_str(KINDS_JSON)?;
let recognition = Rules::default().recognise(&kinds, &extraction, None);
```

Where a value stands is a way too: `tallest` takes the line with the tallest letters on the first page (a title),
`within` the first value in an `area` of it (the composer at the top right) – an area in thousandths of the page:

```json
{"key": "title", "name": "Title", "type": "text", "find": [{"way": "tallest", "area": {"left": 0, "top": 0, "right": 1000, "bottom": 300}}]}
```

What words and labels cannot express – an instrument and its voice from "2. Trompete in B", a tax number with its
check digits – your program writes as code behind `Recogniser` and puts after the rules in a `Chain`:

```rust
struct Parts { /* your instruments */ }

impl Recogniser for Parts {
    fn recognise(&self, kinds: &[aktujo_core::doc::Kind], extraction: &aktujo_extract::Extraction, kind: Option<&str>)
        -> aktujo_rules::Recognition
    {
        // read `extraction.pages[..].lines`, return the kind and fields you found
        aktujo_rules::Recognition::default()
    }
}

let recogniser = Chain(vec![Box::new(Rules::default()), Box::new(Parts { /* … */ })]);
```

Everything recognised is a **suggestion** with a confidence, the rule that found it and the line it came from; a
person confirms it. Your program keeps the result in its own tables – or as events of `aktujo_core::doc`
(`Recognition::events`), if it keeps its documents in an aktujo log.

## Your own tables

aktujo does not reach into your database. A server keeps its tables (PostgreSQL with sqlx, say) and adds a column for
the hash of each original; the event log, sync and end-to-end encryption of the core come in when your program needs
them.

When they do, they come from kernoid: `kernoid_spaces::streams::Streams` keeps a space of streams – the space stream,
one stream per document, each with its own keys – in a `kernoid_spaces::store::Store` (SQLite, SQLCipher with the
feature `sqlcipher`), and `aktujo-service` writes aktujo's events into it with `aktujo_core::CRYPT_DOMAIN`. A space is
founded on the device (`found_local`), brought to a relay later (`publish`), and what is written offline waits in the
store until `sync` sends it:

```rust
use kernoid_spaces::{store::Store, streams::Streams};

let mut streams = Streams::open(aktujo_core::CRYPT_DOMAIN, "server".parse()?, Store::open(&path)?);
let space = streams.join(&invitation, Some("Server"), None)?;     // a member of the space, like a device
streams.sync(&space)?;
```

The client is synchronous: from an async handler, call it in `tokio::task::spawn_blocking`. A server whose spaces
live in PostgreSQL – kernoid's node (`kernoid-relay`, feature `node`) – is how [aktujo's own server](server.md)
does it; `crates/aktujo-server` shows how `aktujo-service` stands on it, and acts for the people who are signed in.

## Files you did not make

A PDF can be made to fill all memory or to be drawn without end, and it can come from anyone who may add a document or
share one with you. `aktujo-scan` refuses a page whose pictures would unpack to more than 600 MB, and panics while
reading or drawing are errors there and in `aktujo-extract`. The rest cannot be stopped from within.
So let a program of your own begin with

```rust
fn main() {
    aktujo_service::work_apart();
    // … the program
}
```

`aktujo-service` then starts the program once more for each file it reads or draws. That process gets the file and
nothing else, not even the environment. It ends when it takes more than its share of the memory – at most 2 GiB, less on a
small machine or in a container ([how much](server.md#files-that-harm)) –, when a page takes more than five minutes to read
or one to draw, and after half an hour of reading or ten minutes of drawing in all. The document counts as one that could
not be read, and is tried again only when somebody asks for it (`Workspace::read_again`). A document that is not read within 20 seconds is put behind the others and read in a
place of its own, one at a time.

It cannot be forgotten where it matters: without the call `Reader::builtin()` is an error and `aktujo-server` does not
start. A test, whose `main` is not yours, says that it does without: `Reader::in_process()`, `Program::in_process()`. Reading
with `Reader::text_layer()` and drawing (`page_png` and what else is in `improving`) work in your own process without it.

Where that does not go, a file made for it can still end your program or keep one of its threads busy:

- on **iOS**, which lets no app start a program, and in **apps of Flutter**, whose program is not yours to begin – there a
  document at which the app ended three times is not read again;
- with an `Extractor` of your own (`Reader::new`), and with `aktujo-extract` and `aktujo-scan` used directly.

On **macOS and Windows** the system does not hold a process to its memory, or only for large pieces of it. There your
program looks five times a second at how much the process holds, and ends it above its share – on a Mac 1.2 GiB with 8 GB
of memory, 1.3 GiB with 16 GB, 2 GiB from 24 GB on; on Windows, where the memory of the machine is not asked for (OPEN),
always 2 GiB. One that takes memory as fast as it can gets some more: up to 4.3 GiB where the limit was 2 GiB. It asks `/usr/bin/footprint`, which also counts what macOS
has compressed, or `ps` where that does not answer; on Windows `tasklist`, which does not count what was moved to the disk
– and there it was never tried (OPEN). If none of them can be started, as in a sandbox, the memory is not limited.

When your program ends, whether by itself, by `SIGKILL` or with its terminal, the process at a file ends too: its standard
input is closed then (on Windows not tried, OPEN).

When your program is stopped, drop the `Worker`: it ends the process at a file, and the document is read from the beginning
after the next start. That a service manager also tells the process itself to end (`SIGTERM`, `SIGINT`, `SIGHUP`) does not
count against the document. If that happens three times to one file while your program goes on, the file counts as one that
could not be read. Ctrl-C in a terminal reaches your program only – on Windows, too, but that was never tried there (OPEN).

## On aktujo's server

A program for many people that wants more than the libraries – accounts, organisations, spaces with rights, reading,
search, guest links, aktujo's API – can be built on [aktujo's server](server.md) and add its own to it. `aktujo-server`
is AGPL-3.0-or-later, and so is what is built on it.

```rust
use aktujo_server::{Brand, Caller, Program, run_with};
use axum::{Router, routing::{get, post}};

let reader = Reader::builtin()?.with_recogniser(Box::new(recogniser));   // the chain above
let program = Program::new()
    .tables(&TABLES)                                                     // a kernoid_db::Part
    .jobs(|organisations| handlers(organisations.clone()))               // kernoid_platform::jobs::worker::Handlers
    .holder(|organisations| Arc::new(Players(organisations.clone())))    // a Holder of kernoid_privacy
    .reader(reader)
    .web_app("/music/")
    .brand(Brand::new("Music School")?);                                  // people sign in to your program
run_with(Path::new("server.toml"), program, |server| {
    let quick = Router::new().route("/music/", get(app)).route("/music/api/works", get(works));
    let transfers = Router::new().route("/music/api/scans", post(scan)).layer(DefaultBodyLimit::max(64 << 20));
    (quick, transfers)
})
.await?;
```

- **Files of others.** Call `aktujo_service::work_apart()` first in `main`: then files are read and drawn in processes
  of their own, with limits, and one made to break the server only fails itself
  ([above](#files-you-did-not-make)). Without it the server does not start.
- **Routes.** A handler that takes a `Caller` answers whoever is signed in, over both ways of signing in; anyone else
  gets `401`. `caller.act(|workspace| …)` works in the workspace as that account sees it, and writes in its name;
  afterwards call `caller.organisation.syncer().written()`, and `worker().wake()` for a new file. `syncer().wake()` asks the
  relay about every document: for changes to who is in a space, not after each change to a document. A handler without a `Caller` is open to all.
  `quick` has kernoid's bounds, 2 MiB and 30 seconds; `transfers` set their own. `/aktujo` is aktujo's, and kernoid has
  paths of its own (`/v1`, `/app`, `/login`, `/oauth` …): keep yours below one name. A path that is taken stops the
  program at its start.
- **What need not be read.** Your program may cut parts out of a document or make a file of what is known already.
  `Adding { skip_reading: true, .. }` adds it without its text being read (`&read=false` over HTTP);
  `Workspace::read_again` has it read after all.
- **People.** `caller.organisation.add_all(…)` adds many accounts to a space at once, all or none, and names each that was
  refused; `add(…)` adds one. The organisation does nothing else meanwhile, and it takes longer the more persons a space
  has: add hundreds in parts, in a job. `members(…)` lists everyone in a space with the account they are – without asking whether
  the caller may know: that is for your program to decide.
- **Tables** are made at the start and granted to the role the server works as. Read and write them through
  `organisations.db()`. aktujo's own tables are no interface.
- **Jobs** run in kernoid's worker, and are added through `server.kernoid()`'s queue. An `Organisation` is worked on from
  a thread that may block (`tokio::task::spawn_blocking`). A job that takes long stops when it is `cancelled`: the server is
  ending then, and gives its database to the next.
- **Holders** say what your tables hold about people, so that exports and erasures reach it. Without one they miss it:
  aktujo cannot know. Yours are asked before aktujo's; while they erase, `Organisation::persons` still says who the
  account is in the spaces. They may be asked again for what they have erased already.
- **A web app of your own** takes the place of aktujo's: `/` and signing in lead to it. The API below `/aktujo/api/v1`
  and the pages of guest links stay; without `web_app`, aktujo's web app stays beside your routes.
- **Your brand** – name, logo, icon and accent colour – stands in place of kernoid's where people sign in, on the page of
  their account and in the mail they get: [`Brand`](https://kernoid.dev/building-on-kernoid/#the-programs-brand) says what
  the pictures and colours have to be. With `[provider]` people sign in there, and it changes nothing.
- **Spaces of their own.** Everyone who is signed in may found spaces through aktujo's API. Where your program decides
  which spaces there are – one for each choir, say –, `Program::without_own_spaces()` leaves it to administrators:
  `POST /aktujo/api/v1/spaces` answers `403` to everyone else, `may_found` in `/status` says so beforehand, and aktujo's
  web app does not offer it. Administrators are the accounts that may manage the organisation (kernoid's
  `tenant.manage`, in the role `tenant_admin`), as of now; with `[provider]` aktujo knows of none, and only your program
  founds spaces. It does with `Organisation::found_for`, which asks nobody: check in your route who may. Spaces that are
  there stay, with everything people may do in them. Devices cannot bring a space to a server in either case.
- With `[provider]` there are neither jobs nor holders – no worker runs, and a provider does not say when an account
  goes –, and the server refuses to start with them.

To start the server inside a program of your own shape – in tests, say – use `Server::start_with`, `router_with` and
`serve_app`, which `run_with` puts together. `crates/aktujo-server/tests/program.rs` is a small program with all of it.

## Versions

The crates follow semantic versioning; before 1.0 a new minor version (0.2 → 0.3) may change their API. Each release
lists what changed.
