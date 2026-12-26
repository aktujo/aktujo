<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Changelog

What changes from release to release, for those who run aktujo and those who build on it. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org) –
before 1.0, a minor version (0.8) may change the API and the crates, and says how to upgrade here. Releases up to 0.7.0
are on [GitHub](https://github.com/aktujo/aktujo/releases).

## [Unreleased]

Crates are named and cut as in every falkOSS project. For those who run aktujo the commands, the API, the data
folder and the events stay as they are; only a server's log filter may need a new name (below). **Upgrading a program that
builds on the crates:**

| Up to 0.7.0 | From the next version |
|---|---|
| `aktujo-sdk`: `aktujo_sdk::…` | `aktujo-service`: `aktujo_service::…`, the features as before |
| `aktujo-locales`: `aktujo_locales::…`, `locales/<language>.json` | `aktujo-i18n`: `aktujo_i18n::…`, the files as before |
| `aktujo-doc`: `aktujo_doc::…` | `aktujo-core`, module `doc`: `aktujo_core::doc::…` |
| `aktujo_doc::{Audience, Owner}` | `aktujo_core::{Audience, Owner}`, as before; `doc` does not repeat them |
| `kernoid-base`, `kernoid-config` beside aktujo's crates | `kernoid-core`, `kernoid-runtime` ([kernoid's changelog](https://github.com/kernoid/kernoid/blob/main/CHANGELOG.md)): their types are others than those of kernoid 0.10, so both move at once |
| `aktujo_server`: `kernoid_config::log::{FilterError, InitError}` in `ServerError` | `kernoid_runtime::logging::{FilterError, InitError}`; `SettingsError` has `Kernoid` beside `Read` |

### Changed

- `aktujo-doc` is now the module `doc` of `aktujo-core`. `aktujo-core` takes `kernoid-core` with its feature `log`.
- `aktujo-locales` is now `aktujo-i18n`.
- `aktujo-sdk` is now `aktujo-service`.
- On the next kernoid: `kernoid-core` in place of `kernoid-base`; `kernoid-runtime` for the command line, the settings, the
  logs and the HTTP listener. `aktujo-api` no longer takes `kernoid-config`.
- Lines the server logs about its listener have the target `kernoid_runtime::serve`, before `kernoid_config::serve`: a
  filter that names it (`log.filter`, `RUST_LOG`) has to be changed.
- For those who work on aktujo: the tests take their relay from `kernoid-relay`, feature `testing`; the crate
  `aktujo-test-relay` is gone, and `KERNOID_TEST_RELAY` replaces `AKTUJO_TEST_RELAY`.
