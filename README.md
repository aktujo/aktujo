# aktujo

**Your documents, kept safe – end to end.** A [falkOSS](https://falkoss.org) project.

**aktujo** takes care of a document's whole life: scan or upload it, read and label it, keep every version, find and share it – every step in an audit log. Routing it through approvals and signatures is planned. Documents are end-to-end encrypted and stay where you want them – on your own devices, synced and shared through a relay that cannot read them. aktujo runs on your own computer, as a server for organisations, and can be built into other apps. Free software – everything included, no telemetry.

aktujo is at its beginning; the [releases](https://github.com/aktujo/aktujo/releases) run on Linux, macOS and Windows.
Why aktujo exists and what it wants to become is in the [whitepaper](https://github.com/aktujo/whitepaper), what is
planned in [docs/roadmap.md](docs/roadmap.md).
The website is [aktujo.org](https://aktujo.org), the documentation is at [aktujo.dev](https://aktujo.dev).

| Path | What |
|---|---|
| [crates/](crates/) | on kernoid's foundation (`kernoid-core`, `-blob`, `-codec`, `-crypt`, `-spaces`, `-search`, `-http`, [RFC 0012](docs/rfc/0012-on-kernoid.md)) – spaces of streams, one stream per document; documents (MIT): `aktujo-extract` (text from PDFs and images), `-rules` (suggestions from the kinds' rules), `-scan` (improving scans); the domain and the workspace (MIT): `aktujo-core` (the domain: documents, kinds as data, rights), `-service` (the workspace – the one layer every interface and the apps use); the program (AGPL): `aktujo-api` (HTTP/JSON), `-server` (a server for many people), `-tui` (terminal), `aktujo` (the command line) |
| [web/](web/) | the web app – Svelte and TypeScript, embedded into the binary |
| [api/](api/) | the API description in OpenAPI, generated from the code |
| [deploy/](deploy/) | a server for many people with Docker Compose; its image is the [Dockerfile](Dockerfile)'s |
| [docs/](docs/) | the documentation site – Jekyll, published by GitHub Actions; the design in [docs/rfc/](docs/rfc/) |

The brand kit lives in its own repository, [aktujo/brand](https://github.com/aktujo/brand).

## Install

Each [release](https://github.com/aktujo/aktujo/releases) has the program for Linux (x86-64, ARM64), macOS (Apple
silicon) and Windows (x64), in two builds: **`aktujo`** with everything, and
**`aktujo-minimal`** without scanning, OCR and object stores – smaller, for a small machine or an old computer; both read
and write the same data. Unpack it, check it against `SHA256SUMS`, and run it:

```sh
aktujo serve        # the archive in the browser, on http://127.0.0.1:8071
aktujo tui          # the same archive in the terminal
```

For many people with accounts there is [a server mode](https://aktujo.dev/server.html), also as a container image,
`ghcr.io/aktujo/aktujo`, with a [compose file](deploy/compose.yaml).

With Rust (1.99 or newer) it also comes from crates.io – the web app and the OCR models included:

```sh
cargo install aktujo                          # everything
cargo install aktujo --no-default-features    # like aktujo-minimal (the program is still called aktujo)
```

The binaries are not signed yet (OPEN): macOS and Windows ask before they run one from the internet. More – export
and import, a key file for servers – on [aktujo.dev](https://aktujo.dev/install.html); to build the libraries into
a program of your own, see [Build it in](https://aktujo.dev/embedding.html).

## Try it from the source


```sh
(cd web && pnpm install && pnpm build)   # the web app the binary embeds (into crates/aktujo-web/web)
cargo run -- serve                       # the archive in the browser, on http://127.0.0.1:8071
cargo run -- tui                         # the same archive in the terminal
cargo run -- serve --memory              # to try it out: nothing is kept, no key is stored
```

A space lives on the device first. It can be brought to a relay later – a [kernoid](https://kernoid.org) that keeps
relays, run by yourself ([install](https://aktujo.dev/install.html)) – and synchronised between devices and shared with
other people: end-to-end encrypted, the relay sees neither keys nor content; what is written offline waits until the
relay is reached again. In the web app it is under
*Sync and sharing*; joining with an invitation, naming the device and bringing a space back with its recovery code are
in the settings.

The documents live in a data folder – `aktujo` in the folder for application data of the user (on macOS
`~/Library/Application Support/aktujo`, on Linux `~/.local/share/aktujo`, on Windows `%APPDATA%\aktujo`), or the one
given with `--data`. It is encrypted; its key is kept in the key store of the operating system. The interfaces speak
English and German – their texts are data in `crates/aktujo-i18n/locales/`.

`cargo run --no-default-features -- …` builds `aktujo-minimal`: without scanning and OCR, so without the models. The
models come as crates from [aktujo/models](https://github.com/aktujo/models).

## The name

```
akto   a document that attests something
 -ujo  a container for it
      → aktujo
```

*aktujo* is Esperanto for a document folder. *akto* is an official document that attests something – a notice, a contract, a certificate – and the suffix *-ujo* makes a container for it. The Reta Vortaro, one of the standard dictionaries, describes an *aktujo* as a container for documents, at its simplest a folded sheet of cardboard. Said ak-TU-jo, stressed on the second-to-last syllable like every Esperanto word.

## Principles

- **Everything included** – one edition, every feature free; no paid tiers, licence keys or unlocks.
- **No telemetry** – only connections that are technically needed or that users start themselves.
- **In the open** – issues, plans, reviews and decisions happen in public.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Every commit is signed off under the
[Developer Certificate of Origin](https://developercertificate.org) (`git commit -s`); there is no CLA.

## Licence

The program – its API, web app, terminal interface and command line – is under
[AGPL-3.0-or-later](LICENSES/AGPL-3.0-or-later.txt); the libraries others build in – the core, the document crates,
`aktujo-core` and the workspace `aktujo-service`, which the apps are built on – are under [MIT](LICENSES/MIT.txt), marked in each
crate's `Cargo.toml` ([RFC 0006](docs/rfc/0006-apps-and-sdk.md)). The API's
description (`api/openapi.json`) is under MIT too, so that every client may generate code from it; the documentation's
text is under [CC BY 4.0](LICENSES/CC-BY-4.0.txt). An SPDX header in every source file ([REUSE](https://reuse.software)). The
copies of the brand's artwork are under [CC BY-ND 4.0](LICENSES/CC-BY-ND-4.0.txt); the brand (name, logo, marks)
itself is not covered by any licence.

© 2026 falkOSS – Falcon Lake Open Source Software gUG (haftungsbeschränkt) i. G. and the aktujo contributors
