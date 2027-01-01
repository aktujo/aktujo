// SPDX-License-Identifier: AGPL-3.0-or-later
// What a space does not show yet: changes a device with a wrong clock dated too far ahead.
import type { Space } from "./api";
import { t } from "./i18n.svelte";

/** The last time a date can have; an event can have a later one. */
const LAST = 8_640_000_000_000_000;

export function dayOf(ms: number): string {
  return new Date(Math.min(ms, LAST)).toLocaleDateString();
}

/** What is said of it above the documents. */
export function heldBack(held: NonNullable<Space["held_back"]>): string {
  const by = held.by.length ? t("held.by", { names: held.by.join(", ") }) : "";
  return t("held.back", { count: held.changes, day: dayOf(held.until), by });
}
