// SPDX-License-Identifier: AGPL-3.0-or-later
// What is not shown yet: changes a device with a wrong clock dated too far ahead, in a space or about a document.
import type { Schemas } from "./api";
import { t } from "./i18n.svelte";

type Held = Schemas["HeldBackView"];

/** The last time a date can have; an event can have a later one. */
const LAST = 8_640_000_000_000_000;

function dayOf(ms: number): string {
  return new Date(Math.min(ms, LAST)).toLocaleDateString();
}

/** The devices, each with how many changes and until when. */
export function heldBy(held: Held): string {
  return held.by
    .map((by) => t("held.by", { name: by.name ?? by.device, count: by.changes, day: dayOf(by.until) }))
    .join(", ");
}

/** What is said of a space above its documents. */
export function heldBack(held: Held): string {
  return t("held.back", { count: held.changes, day: dayOf(held.until), by: heldBy(held) });
}

/** Shows what would be lost with a document and asks; what to send as `confirmed`, or nothing. */
export function confirmed(held: Held, title: string): string | undefined {
  return confirm(t("held.confirm", { by: heldBy(held), title })) ? held.code : undefined;
}

/** The same for all documents of a person who is forgotten. */
export function confirmedPerson(held: Held, name: string): string | undefined {
  return confirm(t("held.confirmPerson", { by: heldBy(held), name })) ? held.code : undefined;
}
