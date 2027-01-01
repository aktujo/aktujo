<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { addAccount, api, atServer, type Space } from "./lib/api";
  import AccessPanel from "./AccessPanel.svelte";
  import LinksPanel from "./LinksPanel.svelte";
  import { confirmedPerson } from "./lib/held";
  import { t } from "./lib/i18n.svelte";
  import type { components } from "./lib/api-types";

  type Member = components["schemas"]["MemberView"];
  type Device = components["schemas"]["MemberDeviceView"];
  type Permission = components["schemas"]["PermissionName"];

  let { space, onclose, onchange }: { space: Space; onclose: () => void; onchange: () => void } = $props();

  let name = $state("");
  let relay = $state("");
  let foundingKey = $state("");
  let code = $state<string | null>(null);
  let anotherPerson = $state(false);
  let given = $state<Permission[]>(["write"]);
  let invitation = $state<string | null>(null);
  let copied = $state(false);
  let members = $state<Member[]>([]);
  let report = $state("");
  let error = $state("");
  let busy = $state(false);
  let address = $state("");
  let role = $state("user");
  let roles = $state<components["schemas"]["RoleView"][]>([]);

  let rights = $state<components["schemas"]["RoleView"]["rights"]>([]);

  const mayAdd = $derived(rights.includes("members") && rights.includes("roles"));

  async function loadRoles() {
    const { data } = await api.GET("/api/v1/spaces/{space}/roles", { params: { path } });
    rights = data?.mine ?? [];
    // The server's own role is not for people.
    roles = (data?.roles ?? []).filter((r) => !r.rights.includes("act"));
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = await addAccount(space.id, address.trim(), role);
    busy = false;
    if (!error) address = "";
    loadMembers();
  }

  const writes = $derived(space.permissions?.includes("write") ?? false);
  const manages = $derived(space.permissions?.includes("members") ?? false);
  const path = $derived({ space: space.id });
  const mine = $derived((space.permissions ?? []) as Permission[]);

  async function loadMembers() {
    if (space.waiting) {
      members = [];
      return;
    }
    const { data, error: problem } = await api.GET("/api/v1/spaces/{space}/members", { params: { path } });
    members = data ?? [];
    if (problem) error = problem.error;
  }

  async function rename(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.PUT("/api/v1/spaces/{space}", { params: { path }, body: { name } });
    error = problem?.error ?? "";
    onchange();
  }

  async function start(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/sync/start", {
      params: { path },
      body: { relay, founding_key: foundingKey.trim() || undefined },
    });
    busy = false;
    error = problem?.error ?? "";
    if (data) {
      code = data.recovery_code;
      foundingKey = "";
      onchange();
    }
  }

  async function syncNow() {
    busy = true;
    const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/sync", { params: { path } });
    busy = false;
    error = problem?.error ?? "";
    if (data) {
      report = t("sync.report", { received: data.received, sent: data.sent });
      if (data.added.length) report += ` · ${t("sync.added", { count: data.added.length })}`;
      if (data.queued) report += ` · ${t("sync.queued", { count: data.queued })}`;
    }
    onchange();
    loadMembers();
  }

  async function invite(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/invitations", {
      params: { path },
      body: { another_person: anotherPerson, permissions: given.filter((p) => mine.includes(p)) },
    });
    error = problem?.error ?? "";
    invitation = data?.invitation ?? null;
    copied = false;
  }

  async function copy() {
    if (!invitation) return;
    try {
      await navigator.clipboard.writeText(invitation);
      copied = true;
    } catch {
      copied = false;
    }
  }

  function permissions(device: Device): string {
    if (!device.permissions.length) return t("sync.readOnly");
    return device.permissions.map((p) => t(`permissions.${p}`)).join(", ");
  }

  async function remove(id: string, name: string, person = false) {
    if (!confirm(t(atServer ? "account.removeConfirm" : "sync.removeConfirm", { name }))) return;
    // A person's documents stay with the space – unless the person asked to be forgotten.
    const leaving = person && confirm(t("sync.eraseConfirm", { name })) ? "erase" : "space";
    busy = true;
    let code: string | undefined;
    for (;;) {
      const { error: problem } = await api.DELETE("/api/v1/spaces/{space}/members/{member}", {
        params: { path: { space: space.id, member: id }, query: { leaving, confirmed: code } },
      });
      // What is not shown yet of their documents is shown before, and confirmed.
      error = problem?.held_back ? "" : (problem?.error ?? "");
      code = problem?.held_back ? confirmedPerson(problem.held_back, name) : undefined;
      if (!code) break;
    }
    busy = false;
    loadMembers();
  }

  function time(ms: number): string {
    return new Date(ms).toLocaleString();
  }

  $effect(() => {
    name = space.name ?? "";
  });
  $effect(() => {
    void [space.id, space.relay, space.waiting];
    loadMembers();
    if (atServer) loadRoles();
  });
</script>

<article>
  <button class="link" onclick={onclose}>← {t("doc.back")}</button>
  <h1>{t(atServer ? "account.sharing" : "sync.title")}</h1>
  {#if error}<p class="error">{error}</p>{/if}

  {#if writes}
    <form class="row" onsubmit={rename}>
      <input bind:value={name} aria-label={t("space.name")} />
      <button type="submit" disabled={!name.trim() || name === space.name}>{t("space.rename")}</button>
    </form>
  {:else}
    <h2>{space.name ?? "…"}</h2>
  {/if}

  {#if atServer}
    <h2>{t("sync.members")}</h2>
    <ul class="versions">
      {#each members.filter((m) => !m.rights.includes("act")) as member (member.person)}
        {@const name = member.name ?? member.person.slice(0, 12)}
        <li>
          <span>{name}{#if member.you}&nbsp;({t("account.you")}){/if} <span class="note">{member.role}</span></span>
          {#if manages && !member.you}
            <button class="danger small" onclick={() => remove(member.person, name, true)} disabled={busy}>
              {t("sync.remove")}
            </button>
          {/if}
        </li>
      {/each}
    </ul>
    {#if mayAdd}
      <h2>{t("account.add")}</h2>
      <p class="note">{t("account.addHint")}</p>
      <form class="row" onsubmit={add}>
        <input bind:value={address} placeholder={t("account.address")} aria-label={t("account.address")} required />
        <select bind:value={role} aria-label={t("access.role")}>
          {#each roles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
        </select>
        <button type="submit" disabled={busy || !address.trim()}>{t("account.add")}</button>
      </form>
    {/if}
  {:else if code}
    <section class="code" aria-live="polite">
      <h2>{t("sync.code")}</h2>
      <p>{t("sync.codeHint")}</p>
      <pre>{code}</pre>
      <button onclick={() => (code = null)}>{t("sync.codeDone")}</button>
    </section>
  {:else if !space.relay}
    <p>{t("sync.notYet")}</p>
    {#if space.queued}<p class="note">{t("sync.queued", { count: space.queued })}</p>{/if}
    <form class="stack" onsubmit={start}>
      <input bind:value={relay} placeholder="https://relay.example.org" aria-label={t("sync.relay")} required />
      <p class="note">{t("sync.relayHint")}</p>
      <input
        type="password"
        autocomplete="off"
        bind:value={foundingKey}
        placeholder={t("sync.foundingKey")}
        aria-label={t("sync.foundingKey")}
      />
      <p class="note">{t("sync.foundingKeyHint")}</p>
      <button type="submit" disabled={busy || !relay.trim()}>{t("sync.start")}</button>
    </form>
  {:else}
    <p>{t("sync.via", { relay: space.relay })}</p>
    {#if space.queued}<p class="note">{t("sync.queued", { count: space.queued })}</p>{/if}
    {#if space.waiting}
      <p class="note">{t("sync.waiting")}</p>
    {/if}
    <p class="note">
      {space.synced_at ? t("sync.last", { time: time(space.synced_at) }) : t("sync.never")}
    </p>
    {#if space.sync_problem}<p class="error">{t("sync.problem", { problem: space.sync_problem })}</p>{/if}
    <p class="row">
      <button class="primary" onclick={syncNow} disabled={busy}>{t("sync.now")}</button>
      {#if report}<span class="note">{report}</span>{/if}
    </p>

    {#if !space.waiting}
      <h2>{t("sync.invite")}</h2>
      <p class="note">{t("sync.inviteHint")}</p>
      <form class="row" onsubmit={invite}>
        <select bind:value={anotherPerson} aria-label={t("sync.invite")}>
          <option value={false}>{t("sync.inviteDevice")}</option>
          {#if manages}<option value={true}>{t("sync.invitePerson")}</option>{/if}
        </select>
        {#each mine as permission (permission)}
          <label><input type="checkbox" value={permission} bind:group={given} /> {t(`permissions.${permission}`)}</label>
        {/each}
        <button type="submit">{t("sync.invite")}</button>
      </form>
      {#if invitation}
        <label class="invitation">
          {t("sync.invitation")}
          <textarea readonly rows="3">{invitation}</textarea>
        </label>
        <button onclick={copy}>{copied ? t("sync.copied") : t("sync.copy")}</button>
      {/if}
    {/if}

    {#if members.length}
      <h2>{t("sync.members")}</h2>
      <ul class="versions">
        {#each members as member (member.person)}
          {@const name = member.name ?? member.person.slice(0, 12)}
          <li>
            <strong>{name}</strong> <span class="note">{member.role}</span>
            {#if manages && !member.you}
              <button class="danger small" onclick={() => remove(member.person, name, true)} disabled={busy}>
                {t("sync.remove")}
              </button>
            {/if}
          </li>
          {#each member.devices as each (each.id)}
            {@const label = each.name ?? each.device}
            <li>
              <span>
                &nbsp;&nbsp;{label}{#if each.this}&nbsp;({t("sync.thisDevice")}){/if}
                <span class="note"> · {permissions(each)}</span>
              </span>
              {#if manages && !each.this}
                <button class="danger small" onclick={() => remove(each.id, label)} disabled={busy}>
                  {t("sync.remove")}
                </button>
              {/if}
            </li>
          {/each}
        {/each}
      </ul>
    {/if}
  {/if}

  {#if !space.waiting}<LinksPanel space={space.id} />{/if}
  <AccessPanel {space} {members} {onchange} />
</article>
