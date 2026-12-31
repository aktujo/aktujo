---
title: Install
nav_order: 2
---

# Install and start

## The program

Each [release](https://github.com/aktujo/aktujo/releases) has the program in two builds, for these platforms:

| Platform | `aktujo` | `aktujo-minimal` |
|---|---|---|
| Linux x86-64 | yes | yes |
| Linux ARM64 | yes | yes |
| macOS on Apple silicon | yes | yes |
| Windows x64 | yes | yes |

These are the platforms of falkOSS: macOS on Intel is not built; Windows on ARM64 follows once people ask for it
(an issue).

- **`aktujo`** has everything: reading scans by OCR, improving scans, object stores.
- **`aktujo-minimal`** leaves out scanning, OCR and object stores – smaller, for a small machine or an old computer. It
  still reads the text layer of PDFs.

Both read and write the same data folder: you can start with one and change to the other.

1. Download the archive for your platform and `SHA256SUMS` from the release.
2. Check the download: `sha256sum -c SHA256SUMS --ignore-missing` (on macOS `shasum -a 256 -c SHA256SUMS
   --ignore-missing`).
3. Unpack it and put `aktujo` (or `aktujo-minimal`) somewhere on your `PATH`.

The binaries are not signed yet (OPEN). macOS stops a program downloaded from the internet: allow it under *System
Settings → Privacy & Security*, or remove the mark with `xattr -d com.apple.quarantine aktujo`. Windows SmartScreen
asks once: *More info → Run anyway*.

## Start

```sh
aktujo serve                   # the archive in the browser, on http://127.0.0.1:8071
aktujo serve --guests 0.0.0.0:8073   # and the pages of guest links, for people outside the space
aktujo tui                     # the same archive in the terminal
aktujo licenses                # the licences of what others made and is in the program
aktujo --help                  # every command
```

The data is kept in the folder for application data of your user (`--data <folder>` for another one). The
database and the originals are encrypted; the key is in the key store of the operating system, so a copy of the data
folder alone cannot be read. Keep your data safe from losing that key: sync your spaces to a second device, or make
an export.

On a server or in a container, where there is no key store, keep the key in a file of its own:
`--key-file <file>` or `AKTUJO_KEY_FILE=<file>` – made with a new key at the first start. Keep that file apart from
the data folder and its backups: whoever has both can read everything. OPEN: the file protected by a passphrase.

Ten wrong passwords for a guest link from one address close it to that address for a while.

For many people with accounts, there is a [server mode](server.md): `aktujo serve --config server.toml`, also
[in a container](server.md#in-a-container) or [on NixOS](server.md#on-nixos).

## A relay

A space lives on the device first. To synchronise it between devices and share it with other people, bring it to a
relay, run by yourself on a small server or in your home network. The relay keeps sealed records and originals only –
never a key. aktujo has none of its own; there are two, both from [kernoid](https://kernoid.org):

- **[`kernoid-relay`](https://kernoid.dev/relay/)** – a relay by itself: one program, one file, no accounts and no other
  database. For a family, a club, a small team.
- **kernoid** with its service `relay`, on PostgreSQL – where accounts are to found the spaces, or several organisations
  share it (`deploy/compose/relay.yaml` there).

With the first, on the machine that is to be the relay:

```sh
cargo install kernoid-relay --locked --no-default-features --features program
kernoid-relay --data relay-data keys add "Our archive"      # a founding key, shown this once
kernoid-relay --data relay-data --domain aktujo serve
```

In aktujo, its address is then `http://127.0.0.1:8480/relay/aktujo`. For other machines to reach it, it needs HTTPS –
its documentation says how, and how to back it up.

Whoever brings a space to the relay gives the founding key along with the address, once; aktujo does not keep it. Nobody
needs it to join a space: its members invite others. `kernoid-relay keys revoke` ends a key, and the spaces founded with
it go on. A kernoid asks for the token of an account instead, unless the relay is open for a tenant
(`KERNOID__RELAY__OPEN_FOR_TENANT`).

The relay keeps everything in its one file, up to 2 GiB a space and 10 GiB in all. For an archive of scans, let it keep
large originals in a folder (`blob.kind = "folder"`) and raise `limits.space_bytes` and `limits.bytes`; both are in its
documentation.

Relay and devices need the same generation: version 0.10.0 of kernoid or later, and this version of aktujo on every
device of a space.

More:

```sh
aktujo spaces                            # the spaces, with --found <name> to found one
aktujo templates                         # the templates of the catalogs you use
aktujo templates take aktujo/paperwork --space <space>
aktujo export --space <space> --to <folder>       # a space as files, or with --zip as a ZIP
aktujo import --name <space name> <folder or ZIP>   # an export read back in, as a new space
```

An export is **not encrypted**: keep it as safe as the papers in it.

## Updating

Before 1.0 the data folder may change without a way over. This version opens the folders of aktujo 0.6 and later, and 0.6
opens its own. It does not open those of 0.5 and before: they are refused and left as they are. For them, start with a
new folder (`--data <folder>`), and keep the old program for the old one.

## From the source

You need Rust (the version in `rust-toolchain.toml` is installed by `rustup` by itself), Node 26 and pnpm:

```sh
git clone https://github.com/aktujo/aktujo && cd aktujo
(cd web && pnpm install && pnpm build)
cargo run --release -- serve
```

`cargo run --release --no-default-features -- serve` builds `aktujo-minimal` – without the OCR models. The models
come as crates from [aktujo/models](https://github.com/aktujo/models), which cargo fetches by itself.

## From crates.io

With Rust 1.99 or newer, the program comes from crates.io as well – with the web app and the OCR models:

```sh
cargo install aktujo                          # everything
cargo install aktujo --no-default-features    # without scanning, OCR and object stores, like aktujo-minimal
```
