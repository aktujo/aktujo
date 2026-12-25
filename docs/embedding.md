---
title: Build it in
nav_order: 4
---

# Build aktujo into your program

The libraries of aktujo are MIT and on crates.io. Take what you need – each crate stands on its own above the ones it
depends on. They are built on the foundation of [kernoid](https://kernoid.dev) (`kernoid-base`, `-blob`,
`-crypt`, MIT, on crates.io – [RFC 0012](rfc/0012-on-kernoid.md)):

| Crate | For |
|---|---|
| [`kernoid-blob`](https://docs.rs/kernoid-blob) (kernoid's) | originals by their SHA-256 hash, in memory, in a folder or in S3 (features `object`, `s3`) |
| [`aktujo-extract`](https://docs.rs/aktujo-extract) | text with its position from PDFs and images: the text layer, OCR in Rust (`pure`) or by poppler and Tesseract (`external`) |
| [`aktujo-scan`](https://docs.rs/aktujo-scan) | pages of a PDF or an image as pictures: the sheet in a photo found and its perspective corrected, turned, cropped, straightened, grey or black and white, written as an image or a PDF |
| [`aktujo-rules`](https://docs.rs/aktujo-rules) | the kind and the fields of a document from its text, as suggestions – from kinds as data, plus your own code |
| [`aktujo-doc`](https://docs.rs/aktujo-doc) | documents as events: versions, kinds as data, fields suggested and confirmed, owners, audiences and locks |
| [`aktujo-core`](https://docs.rs/aktujo-core) | the domain of the archive: its types and rules, no I/O |
| [`aktujo-sdk`](https://docs.rs/aktujo-sdk) | a whole archive on a device – what the program and the apps use: an encrypted data folder, spaces, documents, reading, search, sync, export ([RFC 0006](rfc/0006-apps-and-sdk.md)) |
| [`kernoid-base`](https://docs.rs/kernoid-base), [`-blob`](https://docs.rs/kernoid-blob), [`-crypt`](https://docs.rs/kernoid-crypt), [`-spaces`](https://docs.rs/kernoid-spaces), [`-search`](https://docs.rs/kernoid-search) (kernoid's, [RFC 0012](rfc/0012-on-kernoid.md)) | the foundation: originals by hash, an event log with hybrid logical clocks (`kernoid-base`, feature `log`), persons, devices and keys, end-to-end encryption, spaces of streams in SQLite, offline first, sync through a kernoid relay, full-text search |

The OCR models are crates of [aktujo/models](https://github.com/aktujo/models) (Apache-2.0):
[`aktujo-extract-det`](https://docs.rs/aktujo-extract-det) finds where text stands,
[`aktujo-extract-latin`](https://docs.rs/aktujo-extract-latin) reads Latin script.

The program aktujo – [`aktujo`](https://docs.rs/aktujo), [`aktujo-api`](https://docs.rs/aktujo-api),
[`aktujo-web`](https://docs.rs/aktujo-web), [`aktujo-tui`](https://docs.rs/aktujo-tui),
[`aktujo-server`](https://docs.rs/aktujo-server) (AGPL) and the texts of its
interfaces, [`aktujo-locales`](https://docs.rs/aktujo-locales) (MIT) – is built on the same crates; nothing of it is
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
(the format of `aktujo_doc::Kind`, the templates of [aktujo/catalog](https://github.com/aktujo/catalog) are
examples) and let `Rules` read them:

```rust
use aktujo_rules::{Chain, Recogniser, Rules};

let kinds: Vec<aktujo_doc::Kind> = serde_json::from_str(KINDS_JSON)?;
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
    fn recognise(&self, kinds: &[aktujo_doc::Kind], extraction: &aktujo_extract::Extraction, kind: Option<&str>)
        -> aktujo_rules::Recognition
    {
        // read `extraction.pages[..].lines`, return the kind and fields you found
        aktujo_rules::Recognition::default()
    }
}

let recogniser = Chain(vec![Box::new(Rules::default()), Box::new(Parts { /* … */ })]);
```

Everything recognised is a **suggestion** with a confidence, the rule that found it and the line it came from; a
person confirms it. Your program keeps the result in its own tables – or as `aktujo-doc` events
(`Recognition::events`), if it keeps its documents in an aktujo log.

## Your own tables

aktujo does not reach into your database. A server keeps its tables (PostgreSQL with sqlx, say) and adds a column for
the hash of each original; the event log, sync and end-to-end encryption of the core come in when your program needs
them.

When they do, they come from kernoid: `kernoid_spaces::streams::Streams` keeps a space of streams – the space stream,
one stream per document, each with its own keys – in a `kernoid_spaces::store::Store` (SQLite, SQLCipher with the
feature `sqlcipher`), and `aktujo-sdk` writes aktujo's events into it with `aktujo_core::CRYPT_DOMAIN`. A space is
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
does it; `crates/aktujo-server` shows how the SDK stands on it, and acts for the people who are signed in.

## Versions

The crates follow semantic versioning; before 1.0 a new minor version (0.2 → 0.3) may change their API. Each release
lists what changed.
