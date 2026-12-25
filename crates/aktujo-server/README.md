<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# aktujo-server

The server mode of [aktujo](https://aktujo.org): organisations with accounts and spaces, sign-in, and a server that
answers people in their browsers and writes what they do in their name
([RFC 0011](https://aktujo.dev/rfc/0011-servers-and-accounts.html)). The program runs it with
`aktujo serve --config server.toml`.

Another program can be built on it, with routes, tables, jobs, a recogniser and a web app of its own: `Program`,
[Build it in](https://aktujo.dev/embedding.html#on-aktujos-server).

Accounts, sign-in, organisations, the relay and the store of the spaces are kernoid's
([kernoid.dev](https://kernoid.dev)). A program with this crate in it is AGPL-3.0 as a whole.
