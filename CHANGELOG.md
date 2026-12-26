<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Changelog

What changes from release to release, for those who run aktujo and those who build on it. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org) –
before 1.0, a minor version (0.8) may change the API and the crates, and says how to upgrade here. Releases up to 0.7.0
are on [GitHub](https://github.com/aktujo/aktujo/releases).

## [Unreleased]

Crates are named and cut as in every falkOSS project. For those who run aktujo nothing changes: the commands, the API,
the data folder and the events stay as they are. **Upgrading a program that builds on the crates:**

| Up to 0.7.0 | From the next version |
|---|---|
| `aktujo-doc`: `aktujo_doc::…` | `aktujo-core`, module `doc`: `aktujo_core::doc::…` |
| `aktujo_doc::{Audience, Owner}` | `aktujo_core::{Audience, Owner}`, as before; `doc` does not repeat them |
| `aktujo-sdk`: `aktujo_sdk::…` | `aktujo-service`: `aktujo_service::…`, the features as before |
| `aktujo-locales`: `aktujo_locales::…`, `locales/<language>.json` | `aktujo-i18n`: `aktujo_i18n::…`, the files as before |

### Changed

- `aktujo-doc` is now the module `doc` of `aktujo-core`. `aktujo-core` takes `kernoid-base` with its feature `log`.
- `aktujo-locales` is now `aktujo-i18n`.
- `aktujo-sdk` is now `aktujo-service`.
