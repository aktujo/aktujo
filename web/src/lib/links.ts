// SPDX-License-Identifier: AGPL-3.0-or-later
// What the administration allows guest links, in words.

import { t } from "./i18n.svelte";
import type { Schemas } from "./api";

/** What each rule says. */
const SAID: Record<string, string> = {
  "links.allowed": "link.rule.allowed",
  "links.expiry_required": "link.rule.expiry",
  "links.max_days": "link.rule.days",
  "links.password_required": "link.rule.password",
  "links.download": "link.rule.download",
};

/** Who set it. */
const BY: Record<string, string> = { operator: "link.by.operator", tenant: "link.by.tenant", place: "link.by.place" };

/** What a rule says, by its name. */
export const rule = (policy: string) => (SAID[policy] ? t(SAID[policy]) : policy);

/** Why a link was not made. */
export function refused(problem: Schemas["Problem"]): string {
  if (!problem.policy) return problem.error;
  const by = problem.origin && BY[problem.origin];
  return t("link.refused", { rule: rule(problem.policy) }) + (by ? ` ${t(by)}` : "");
}

/** The last day a new link may have, as a date field takes it. Ends are days in UTC. */
export function lastDay(days: number | null | undefined): string | undefined {
  if (days == null) return undefined;
  const last = new Date(Date.now() + days * 24 * 60 * 60 * 1000);
  return last.getUTCFullYear() > 9999 || Number.isNaN(last.getTime()) ? undefined : last.toISOString().slice(0, 10);
}
