<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- Who may do what in a space: its settings, roles, groups, and its rules by time. -->
<script lang="ts">
  import { api, atServer, type Kind, type Member, type Right, type Schemas, type Space } from "./lib/api";
  import { byName, nameOf, t } from "./lib/i18n.svelte";

  type Settings = Schemas["SettingsView"];
  type Role = Schemas["RoleView"];
  type Group = Schemas["GroupApiView"];
  type Rule = Schemas["LockRuleView"];
  type Due = Schemas["DueView"];

  let { space, members, onchange }: { space: Space; members: Member[]; onchange: () => void } = $props();

  const EVERY: Right[] = ["read", "write", "members", "roles", "groups", "share", "link", "lock", "unlock", "purge", "act"];
  const RIGHTS = atServer ? EVERY.filter((right) => right !== "act") : EVERY;

  const path = $derived({ space: space.id });
  /** Without a server that acts for the others, and its role: nobody in a browser gives it. */
  const people = $derived(members.filter((m) => !atServer || !m.rights.includes("act")));
  let settings = $state<Settings | null>(null);
  let roles = $state<Role[]>([]);
  const forPeople = $derived(roles.filter((r) => !atServer || !r.rights.includes("act")));
  let mine = $state<Right[]>([]);
  let groups = $state<Group[]>([]);
  let rules = $state<Rule[]>([]);
  let due = $state<Due[]>([]);
  let kinds = $state<Kind[]>([]);
  let conflicts = $state<string[]>([]);
  let error = $state("");
  let note = $state("");

  let myName = $state("");
  let role = $state<Role>({ id: "", name: "", rights: ["read"] });
  let group = $state({ name: "", persons: [] as string[], listed: true });
  let rule = $state<Rule>({ id: "", scope: "all", days: 3650, from: "added", reason: "", new_revisions: false });

  const may = (right: Right) => mine.includes(right);
  const nameOfPerson = (id: string) => members.find((m) => m.person === id)?.name ?? id.slice(0, 12);

  async function load() {
    const [s, r, g, l, d, k, c] = await Promise.all([
      api.GET("/api/v1/spaces/{space}/settings", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/roles", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/groups", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/lock-rules", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/due", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/kinds", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/conflicts", { params: { path } }),
    ]);
    settings = s.data ?? null;
    roles = r.data?.roles ?? [];
    mine = r.data?.mine ?? [];
    groups = g.data ?? [];
    rules = l.data ?? [];
    due = d.data ?? [];
    kinds = k.data ?? [];
    conflicts = c.data ?? [];
  }

  /** Shows what an answer said, then loads anew. */
  async function done(answer: { error?: { error: string } }) {
    error = answer.error?.error ?? "";
    await load();
    onchange();
  }

  async function saveSettings() {
    if (settings) await done(await api.PUT("/api/v1/spaces/{space}/settings", { params: { path }, body: settings }));
  }

  async function nameMe(event: SubmitEvent) {
    event.preventDefault();
    await done(await api.PUT("/api/v1/spaces/{space}/name", { params: { path }, body: { name: myName } }));
    myName = "";
  }

  async function giveRole(person: string, id: string) {
    const params = { path: { space: space.id, person } };
    await done(await api.PUT("/api/v1/spaces/{space}/members/{person}/role", { params, body: { role: id } }));
  }

  async function defineRole(event: SubmitEvent) {
    event.preventDefault();
    const params = { path: { space: space.id, role: role.id } };
    await done(await api.PUT("/api/v1/spaces/{space}/roles/{role}", { params, body: role }));
    if (!error) role = { id: "", name: "", rights: ["read"] };
  }

  async function removeRole(id: string) {
    await done(await api.DELETE("/api/v1/spaces/{space}/roles/{role}", { params: { path: { space: space.id, role: id } } }));
  }

  async function makeGroup(event: SubmitEvent) {
    event.preventDefault();
    await done(await api.POST("/api/v1/spaces/{space}/groups", { params: { path }, body: group }));
    if (!error) group = { name: "", persons: [], listed: true };
  }

  async function removeGroup(id: string) {
    await done(await api.DELETE("/api/v1/spaces/{space}/groups/{group}", { params: { path: { space: space.id, group: id } } }));
  }

  async function defineRule(event: SubmitEvent) {
    event.preventDefault();
    const params = { path: { space: space.id, rule: rule.id } };
    await done(await api.PUT("/api/v1/spaces/{space}/lock-rules/{rule}", { params, body: rule }));
    if (!error) rule = { id: "", scope: "all", days: 3650, from: "added", reason: "", new_revisions: false };
  }

  async function removeRule(id: string) {
    await done(await api.DELETE("/api/v1/spaces/{space}/lock-rules/{rule}", { params: { path: { space: space.id, rule: id } } }));
  }

  async function apply() {
    const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/due", { params: { path } });
    note = data ? t("rules.applied", { locked: data.locked.length, binned: data.binned.length }) : "";
    await done({ error: problem });
  }

  $effect(() => {
    void space.id;
    load();
  });
</script>

{#if error}<p class="error">{error}</p>{/if}

<h2>{t("access.you")}</h2>
<p class="note">{t("access.rights", { rights: mine.map((r) => t(`right.${r}`)).join(", ") || "–" })}</p>
{#if !atServer}
  <form class="row" onsubmit={nameMe}>
    <input bind:value={myName} placeholder={t("access.myName")} aria-label={t("access.myName")} />
    <button type="submit" disabled={!myName.trim()}>{t("doc.save")}</button>
  </form>
{/if}

{#if people.length}
  <h2>{t("access.roles")}</h2>
  <ul class="versions">
    {#each people as m (m.person)}
      <li>
        <span>{m.name ?? m.person.slice(0, 12)}{#if m.you}&nbsp;({t(atServer ? "account.you" : "sync.thisDevice")}){/if}</span>
        <select value={m.role} disabled={!may("roles")} onchange={(e) => giveRole(m.person, e.currentTarget.value)} aria-label={t("access.role")}>
          {#each forPeople as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
        </select>
      </li>
    {/each}
  </ul>
{/if}

<details>
  <summary>{t("access.defineRoles")}</summary>
  <ul class="versions">
    {#each roles as r (r.id)}
      <li>
        <span><strong>{r.name}</strong> <span class="note">{r.rights.map((x) => t(`right.${x}`)).join(", ")}</span></span>
        {#if may("roles")}<button class="link small" onclick={() => removeRole(r.id)}>{t("kinds.remove")}</button>{/if}
      </li>
    {/each}
  </ul>
  {#if may("roles")}
    <form class="row wrap" onsubmit={defineRole}>
      <input bind:value={role.id} placeholder={t("access.roleId")} aria-label={t("access.roleId")} required />
      <input bind:value={role.name} placeholder={t("access.roleName")} aria-label={t("access.roleName")} required />
      {#each RIGHTS as right (right)}
        <label class="check"><input type="checkbox" value={right} bind:group={role.rights} /> {t(`right.${right}`)}</label>
      {/each}
      <button type="submit">{t("doc.save")}</button>
    </form>
  {/if}
</details>

{#if settings}
  <h2>{t("access.settings")}</h2>
  <fieldset class="plain" disabled={!may("roles")}>
    <label>
      {t("access.owners")}
      <select
        value={settings.owners === "space" ? "space" : settings.offer === "space" ? "space-offered" : "adder"}
        onchange={(e) => {
          if (!settings) return;
          const v = e.currentTarget.value;
          settings.owners = v === "space" ? "space" : "chosen";
          settings.offer = v === "space" ? null : v === "space-offered" ? "space" : "adder";
          saveSettings();
        }}
      >
        <option value="adder">{t("access.ownersAdder")}</option>
        <option value="space-offered">{t("access.ownersOffered")}</option>
        <option value="space">{t("access.ownersSpace")}</option>
      </select>
    </label>
    <label class="check">
      <input type="checkbox" bind:checked={settings.private_documents} onchange={saveSettings} />
      {t("access.privateDocuments")}
    </label>
    <label class="check">
      <input type="checkbox" bind:checked={settings.new_revisions} onchange={saveSettings} />
      {t("access.newRevisions")}
    </label>
  </fieldset>
{/if}

<h2>{t("access.groups")}</h2>
<ul class="versions">
  {#each groups as g (g.id)}
    <li>
      <span><strong>{g.name}</strong> <span class="note">{g.persons.map(nameOfPerson).join(", ")}</span></span>
      {#if g.open}<button class="link small" onclick={() => removeGroup(g.id)}>{t("kinds.remove")}</button>{/if}
    </li>
  {/each}
</ul>
{#if may("groups")}
  <form class="row wrap" onsubmit={makeGroup}>
    <input bind:value={group.name} placeholder={t("access.groupName")} aria-label={t("access.groupName")} required />
    {#each people as m (m.person)}
      <label class="check"><input type="checkbox" value={m.person} bind:group={group.persons} /> {m.name ?? m.person.slice(0, 12)}</label>
    {/each}
    <label class="check"><input type="checkbox" bind:checked={group.listed} /> {t("access.listed")}</label>
    <button type="submit">{t("access.makeGroup")}</button>
  </form>
{/if}

<h2>{t("rules.title")}</h2>
<p class="note">{t("rules.hint")}</p>
<ul class="versions">
  {#each rules as r (r.id)}
    <li>
      <span>
        <strong>{r.reason}</strong>
        <span class="note">
          {#if r.scope === "kind"}{@const k = kinds.find((k) => k.id === r.kind)}{k ? nameOf(k) : r.kind}{:else if r.scope === "folder"}{t("rules.inFolder")}{:else}{t("rules.all")}{/if}
          · {t("rules.after", { days: r.days })} {r.from === "field" ? r.key : t("rules.fromAdded")}
        </span>
      </span>
      {#if may("lock")}<button class="link small" onclick={() => removeRule(r.id)}>{t("kinds.remove")}</button>{/if}
    </li>
  {/each}
</ul>
{#if may("lock")}
  <form class="row wrap" onsubmit={defineRule}>
    <input bind:value={rule.id} placeholder={t("access.roleId")} aria-label={t("access.roleId")} required />
    <input bind:value={rule.reason} placeholder={t("doc.lockReason")} aria-label={t("doc.lockReason")} required />
    <select bind:value={rule.scope} aria-label={t("rules.scope")}>
      <option value="all">{t("rules.all")}</option>
      <option value="kind">{t("filter.kind")}</option>
    </select>
    {#if rule.scope === "kind"}
      <select bind:value={rule.kind} aria-label={t("filter.kind")}>
        {#each byName(kinds) as k (k.id)}<option value={k.id}>{nameOf(k)}</option>{/each}
      </select>
    {/if}
    <label>{t("rules.days")} <input type="number" min="1" bind:value={rule.days} /></label>
    <select bind:value={rule.from} aria-label={t("rules.from")}>
      <option value="added">{t("rules.fromAdded")}</option>
      <option value="field">{t("rules.fromField")}</option>
    </select>
    {#if rule.from === "field"}<input bind:value={rule.key} placeholder="date" aria-label={t("rules.fromField")} />{/if}
    <button type="submit">{t("doc.save")}</button>
  </form>
{/if}
{#if due.length}
  <p class="row">
    <span class="note">{t("rules.due", { n: due.length })}</span>
    <button onclick={apply}>{t("rules.apply")}</button>
  </p>
{/if}
{#if note}<p class="note">{note}</p>{/if}

{#if conflicts.length}
  <h2>{t("access.conflicts")}</h2>
  <ul>{#each conflicts as c, i (i)}<li class="note">{c}</li>{/each}</ul>
{/if}
