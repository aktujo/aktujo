---
title: API
nav_order: 5
---

# The API

aktujo serves its API on the device itself: `aktujo serve` listens on `http://127.0.0.1:8071`, the web
app at `/`, the API under `/api/v1`. Requests and answers are JSON; an error is `{"error": "…"}` with a fitting
status. It answers only requests addressed to `localhost`, `127.0.0.1` or `[::1]`, and takes changes only from its
own pages – not from other sites open in the same browser.

The full description in OpenAPI is [`api/openapi.json`](https://github.com/aktujo/aktujo/blob/main/api/openapi.json)
– generated from the code by `aktujo openapi`, and checked by CI to match it. A running server gives the same at
`/api/v1/openapi.json`.

A [server for many people](server.md) has the same API below `/aktujo/api/v1`, for whoever is signed in – see
[At a server](#at-a-server).

Paths below are under `/api/v1`; `{space}` and `{document}` are identities, `D` stands for
`/spaces/{space}/documents/{document}`.

| Method | Path | What |
|---|---|---|
| GET | `/status` | the version, the device, whether this build reads with OCR, whether you may found spaces (`may_found`) |
| GET | `/spaces` | every space on this device; `held_back` says what a space does not show yet, as a device with a wrong clock dated it far ahead: how many `changes`, `until` when at the latest, `by` which devices, and a `code` that stands for exactly these changes |
| POST | `/spaces` | founds a space: `{"name": "…"}` |
| PUT | `/spaces/{space}` | renames a space: `{"name": "…"}` |
| GET | `/spaces/{space}/kinds` | the kinds of documents the space defines – none until someone adds or imports them |
| POST | `/spaces/{space}/kinds` | adds a kind: `{"name": "…"}`; its identity is made from the name |
| PUT, DELETE | `/spaces/{space}/kinds/{kind}` | defines a kind anew – name, fields, words, title, as JSON ([RFC 0005](rfc/0005-pure-core.md)) – or removes it |
| POST | `/spaces/{space}/kind-import` | takes over a file of kinds as it is – a template (it remembers its SHA-256), an export, a list |
| GET, POST, PUT, DELETE | `/sources` | the sources of templates on this device: `{"url"}` to add, `{"url", "on"}` to switch, `?url=…` to remove (not the official catalog) |
| GET | `/spaces/{space}/catalog` | the templates of the sources that are on, read now, each `new`, `taken` or with an `update` |
| POST | `/spaces/{space}/catalog/plan` | what taking a template over would do: `{"source", "template"}` → each kind `new`, `same`, `replace`, `merge` (with conflicts) or `gone` |
| POST | `/spaces/{space}/catalog/take` | takes it over: `{"source", "template", "choices": {"<kind>": "take" \| "theirs" \| "keep" \| "remove"}}` |
| GET | `/spaces/{space}/export` | the space as a ZIP: `space.json`, every version, what was read, `events.jsonl` – not encrypted |
| POST | `/space-import?name=…` | an exported ZIP (the body as it is) read back in as a new space; what could not be taken over is listed |
| GET, POST, PUT, DELETE | `/watches` | the watched folders of this device: `{"space", "folder", "after": "leave" \| "move", "subfolders"}` to add, with `"on"` to switch, `?space=…&folder=…` to stop; each with how the last look went |
| GET | `D/versions/{number}/pages` | how many pages a version has – full build only, like the next four |
| GET | `D/versions/{number}/pages/{page}?width=…` | a page as PNG |
| POST | `D/improve/preview?page=…&width=…` | a page of what improving would make, as PNG: `{"pages", "turns", "deskew", "crop", "colour"}` |
| POST | `D/improve` | improves the newest version into a new one (the same body) |
| POST | `/spaces/{space}/combine` | `{"documents": […], "improve": {…}}` – their pages as the newest version of the first, the others into the bin |
| POST | `/search` | finds documents: `{"words", "spaces", "kind", "folders", "from", "to", "bin", "limit"}` – in every folder given, directly or below, every part optional. `words` is a query: words (stemmed; one shorter than four letters also as the beginning of a word), `"a phrase"`, `-without`, `this OR that`, `( … )`, `begin*`, `title:lease`, a field by its key, `kind:invoice`, `folder:flat`, `date:2026-01..2026-03`; one that asks too much is refused with `422` |
| POST | `/spaces/{space}/documents?name=…` | adds a file – its bytes as the body, its media type as `Content-Type`; optionally `&owner=space\|<person>`, `&private=true`, `&folder=<folder>`, `&read=false` if nobody is to read its text |
| GET | `D` | a document with its fields, versions and suggestions |
| GET | `D/text` | the text read, page by page |
| POST | `D/versions?name=…` | adds a file as the newest version |
| GET | `D/versions/{number}/file` | a version's file; `?download=true` to download it. With `Range: bytes=…` only those bytes (`206`, one range; `416` beyond the end; `If-Range` with the `ETag`), to jump in a recording or a large PDF; guest links as well |
| PUT | `D/title` | `{"title": "…"}` |
| PUT | `D/kind` | confirms the kind: `{"kind": "letter"}`, or `null` for none; the space must have it |
| PUT, DELETE | `D/fields/{key}` | confirms a value – `{"value": {"type": "money", "value": {"amount": "12.50", "currency": "EUR"}}}` – or empties the field |
| POST, DELETE | `D/folders`, `D/folders/{folder}` | files the document into a folder (`{"folder"}`), takes it out |
| PUT | `D/owner` | gives it to the space or a person: `{"owner": "space" \| "<person>"}` |
| PUT | `D/audience` | whom it is shown to besides its owner: `{"grants": [{"to": "space" \| "person" \| "group", "person", "group", "until"}]}`; no grants – private |
| POST | `/spaces/{space}/changes` | changes many documents at once, all or none: `{"changes": [{"documents": […], "change": {"type", "value"}}]}`, in this order; `title`, `kind`, `clear_field`, `owner`, `file` and `unfile` (a folder) with a text, `field` with `{"key", "value"}`, `audience` as above, `trash` and `restore` without a value. At most 200 – each change counted for each of its documents –, else `413`. Answers with the documents that changed; an error names the document it is about, and nothing was written |
| POST, DELETE | `D/locks`, `D/locks/{lock}` | locks the current revision (`{"reason", "new_revisions"}`), lifts a lock |
| GET | `D/revisions/{revision}` | a revision as its snapshot holds it – the one a lock fixed |
| POST | `D/purge` | deletes a document from the bin for good, on every device – not while it is locked. While changes about it are not shown yet (`held_back` of the document) it is `409`, until it is asked with `?confirmed=` and their `code`: show a person the devices, the number and the day before |
| GET, POST | `D/links`, `/spaces/{space}/folders/{folder}/links` | guest links: `{"exactly_this", "expires", "password", "download"}`. Each says whether it is `open` now, when it `ends`, whether a guest `may_download`, and which rule of the administration it is `closed_by`. One the rules do not allow is not made: `403` with the `policy` and its `origin` (`operator`, `tenant` or `place`) |
| GET | `/spaces/{space}/links` | every guest link of the space to a document or folder whoever asks may see, the newest first, each with the `document` or `folder` it shows and its `title` |
| GET | `/spaces/{space}/link-rules` | what the administration allows guest links in the space: `{"allowed", "expiry_required", "max_days", "password_required", "download"}`; without an administration everything |
| DELETE | `/spaces/{space}/links/{link}` | revokes a guest link |
| POST | `D/trash`, `D/restore` | puts the document in the bin, takes it out |
| POST | `D/read` | reads a document once more that could not be read, or one that was not to be read; one that was read is left as it is |
| PUT | `/device` | names this device for the other members: `{"name": "…"}` |
| POST | `/spaces/{space}/sync/start` | brings a space founded on this device to a kernoid relay: `{"relay": "https://…"}`, with `"founding_key"` for a relay that asks for one; answers with the recovery code, shown only now |
| POST | `/spaces/{space}/sync` | synchronises now – first what waits here (`queued` in the space) |
| POST | `/spaces/{space}/invitations` | an invitation for another device of this person or for another person: `{"another_person": false \| true, "permissions": ["write", "members", "purge"]}` – what whoever joins may do, at most what this device may; `[]`: reading; left out: writing |
| POST | `/join` | joins with an invitation: `{"invitation": "…"}` |
| POST | `/recover` | brings a space back: `{"relay", "space", "code"}` |
| GET | `/spaces/{space}/members` | the persons with their devices and what each may do (`write`, `members`, `purge`) |
| DELETE | `/spaces/{space}/members/{member}?leaving=…` | removes a person, or a single device, by its identity; a person's documents go to the space (`space`, the default), to another person (`<person>`), or – `erase`, when the person asked to be forgotten – are purged with their name (while changes about one of these documents are not shown yet it is `409` with `held_back`, until it is asked with `&confirmed=` and its `code`) |
| GET, POST | `/spaces/{space}/folders` | the folders this device can read; makes one: `{"name", "owner", "inside"}` |
| PUT, DELETE | `/spaces/{space}/folders/{folder}` | renames a folder (`{"name"}`), removes it – its documents stay |
| PUT | `/spaces/{space}/folders/{folder}/settings` | `{"audience", "default_kind", "default_owner", "retention": [{"days", "from", "key", "reason"}]}` – inherited by its documents |
| POST, DELETE | `/spaces/{space}/folders/{folder}/folders`, `…/folders/{inner}` | places a folder into another one, takes it out |
| GET | `/spaces/{space}/roles` | the roles, and what the person of this device may do (`mine`) |
| PUT, DELETE | `/spaces/{space}/roles/{role}` | defines a role – `{"name", "rights"}` – or removes it |
| PUT | `/spaces/{space}/members/{person}/role` | gives a person a role: `{"role"}` – and, at a relay, lets the person's devices do there what the role says (this needs the relay) |
| PUT | `/spaces/{space}/name` | the name of this device's person: `{"name"}`; `DELETE /spaces/{space}/members/{person}/name` erases it |
| GET, PUT | `/spaces/{space}/settings` | `{"owners", "offer", "private_documents", "audience", "new_revisions"}` |
| GET, POST | `/spaces/{space}/groups` | groups: `{"name", "persons", "listed"}` |
| PUT, DELETE | `/spaces/{space}/groups/{group}` | renames or lists a group (`{"name", "listed"}`), removes it; `…/persons` adds a person, `…/persons/{person}` takes one out |
| GET | `/spaces/{space}/lock-rules` | the rules that lock documents a number of days after a date |
| PUT, DELETE | `/spaces/{space}/lock-rules/{rule}` | `{"scope": "all" \| "kind" \| "folder", "kind", "folder", "days", "from": "added" \| "field", "key", "reason", "new_revisions"}` |
| GET, POST | `/spaces/{space}/due` | what the rules make due today; applies them (also done after every round of synchronising) |
| GET | `/spaces/{space}/conflicts` | changes that were written but refused – by a lock or for want of a right |

## Guest links

`aktujo serve --guests 0.0.0.0:8073` serves, on an address of its own, the pages of guest links – and nothing else:
`/g/{id}/{secret}` shows what a link shows, asks for its password if it has one, and gives its files. With a
link that allows downloading every file is downloaded; with one that does not, PDFs and pictures (PNG, JPEG, WebP, GIF)
are shown in the browser and every other file is answered with `403` and a page that says why, in the language of
`Accept-Language` – unless whoever runs the server chose otherwise with `--guest-files`
([what that means](server.md#guest-links)). The pages are made by the server, without scripts. A relay alone serves no guest links.
OPEN: TLS – put a proxy in front.

Ten wrong passwords from one address, or a hundred for one link, within an hour are answered with `429` and
`Retry-After` from then on, the right one too.

## At a server

A request needs the cookie of a session – changes then also the header `kernoid-csrf: 1`, from a page of the server – or
`Authorization: Bearer …` with a token of kernoid's or of the provider's. Without, the answer is `401`; `/aktujo/sign-in`
leads to the page to sign in. Everything is answered for the person who asks: what they may not see is not there (`404`),
what they may not do is `403`.

- `GET /status` says who is signed in (`account`), and where the account is managed (`managed_at`), if that is here.
- `POST /spaces` founds a space, and whoever asks is its admin. A program built on the server may leave this to
  administrators ([Build it in](embedding.md#on-aktujos-server)): then it is `403` for others, and `may_found` in `/status` is `false`.
- `POST /spaces/{space}/accounts` adds an account of the organisation: `{"address": "…", "role": "admin" | "user" |
  "guest"}`, or a role of the space.
- `DELETE /spaces/{space}/members/{person}?leaving=…` removes a person, as above.
- Guest links are at `/aktujo/links/{organisation}/g/{id}/{secret}`. With accounts of kernoid's, its [rules](server.md#rules-for-guest-links)
  hold for them; while these cannot be read, links are answered with `503`.
- What is about a device is not there: `/watches`, `/space-import`, `/device`, `/join`, `/recover`, `/spaces/{space}/sync/start`,
  invitations, and changing `/sources`.

`aktujo openapi --server` prints the description, and a server has it at `/aktujo/api/v1/openapi.json`.
