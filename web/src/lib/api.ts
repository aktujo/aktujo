// SPDX-License-Identifier: AGPL-3.0-or-later
// The client of the aktujo API, typed from api/openapi.json (`pnpm api` writes api-types.ts).
import { createClient } from "@kernoid/sdk/openapi";
import type { components, paths } from "./api-types";
import { i18n } from "./i18n.svelte";

/** Where the app is: `/`, or below the path a server for many people has it at – written into the page by who serves it. */
const page = document.querySelector<HTMLMetaElement>('meta[name="aktujo-base"]')?.content;
export const base = page?.startsWith("/") ? page : "/";
/** Whether the app is a server's: people sign in, and nothing here is about a device. */
export const atServer = base !== "/";

/** The address of a path of the API, or of a file of the app. */
export function at(path: string): string {
  return base + path.replace(/^\//, "");
}

/** Signs in, and comes back here. */
function signIn() {
  location.assign(at("/sign-in"));
}

/** What a server asks of a change that comes with the cookie of a session: that a page of its own sent it. */
const FROM_HERE = "kernoid-csrf";

/** Ends the session, and shows the page to sign in; at a provider, its session ends too if it can be asked to. */
export async function signOut(account: components["schemas"]["AccountView"]) {
  const headers = { [FROM_HERE]: "1" };
  if (account.managed_at) {
    await fetch("/v1/sessions/current", { method: "DELETE", headers });
    signIn();
    return;
  }
  const response = await fetch("/auth/logout", { method: "POST", headers });
  const next = ((await response.json().catch(() => null)) as { next?: string | null } | null)?.next;
  if (next) location.assign(next);
  else signIn();
}

export const api = createClient<paths>({ baseUrl: base });

api.use({
  onRequest({ request }) {
    if (atServer) request.headers.set(FROM_HERE, "1");
    return request;
  },
  onResponse({ response }) {
    if (atServer && response.status === 401) signIn();
    return undefined;
  },
});

/** Sends something that the typed client does not: bytes, or what only a server has. */
export async function send(path: string, init: RequestInit): Promise<Response> {
  const headers = new Headers(init.headers);
  if (atServer) headers.set(FROM_HERE, "1");
  const response = await fetch(path.startsWith(base) ? path : at(path), { ...init, headers });
  if (atServer && response.status === 401) signIn();
  return response;
}

/** Adds an account of the organisation to a space – only at a server; answers with what went wrong. */
export async function addAccount(space: string, address: string, role: string): Promise<string> {
  const response = await send(`/api/v1/spaces/${encodeURIComponent(space)}/accounts`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ address, role }),
  });
  if (response.ok) return "";
  return ((await response.json().catch(() => null)) as { error?: string } | null)?.error ?? response.statusText;
}

// The chosen language, so that a suggested title takes the name of its kind in it.
api.use({
  onRequest({ request }) {
    request.headers.set("Accept-Language", i18n.language);
    return request;
  },
});

export type Schemas = components["schemas"];
export type Space = Schemas["SpaceView"];
export type Summary = Schemas["DocumentSummary"];
export type DocumentView = Schemas["DocumentView"];
export type Kind = Schemas["KindView"];
export type Value = Schemas["ValueView"];
export type Folder = Schemas["FolderApiView"];
export type Link = Schemas["LinkApiView"];
export type Member = Schemas["MemberView"];
export type Right = Schemas["RightName"];

/** Sends a file's bytes as they are; the API takes no forms. */
export async function upload(path: string, file: File): Promise<{ ok: boolean; body: unknown }> {
  const response = await send(`${path}?name=${encodeURIComponent(file.name)}`, {
    method: "POST",
    headers: { "Content-Type": file.type || "application/octet-stream" },
    body: file,
  });
  return { ok: response.ok, body: await response.json().catch(() => null) };
}

/** The address of a version's file. */
export function fileUrl(space: string, document: string, number: number, download = false): string {
  const path = at(`/api/v1/spaces/${encodeURIComponent(space)}/documents/${encodeURIComponent(document)}`);
  return `${path}/versions/${number}/file${download ? "?download=true" : ""}`;
}

/** A value as it is read. */
export function shown(value: Value, yes: string, no: string): string {
  switch (value.type) {
    case "money":
      return `${value.value.amount} ${value.value.currency}`;
    case "flag":
      return value.value ? yes : no;
    default:
      return value.value;
  }
}
