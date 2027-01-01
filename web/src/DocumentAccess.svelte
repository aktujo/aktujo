<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- A document's folders, owner, audience, locks, guest links – and purging it from the bin. -->
<script lang="ts">
  import { api, atServer, type DocumentView, type Folder, type Link, type Schemas } from "./lib/api";
  import LinkLine from "./LinkLine.svelte";
  import { confirmed, heldBy } from "./lib/held";
  import { t } from "./lib/i18n.svelte";
  import { lastDay, refused, rule } from "./lib/links";

  let {
    space,
    document,
    me,
    took,
    ongone,
  }: {
    space: string;
    document: DocumentView;
    /** The person of this device. */
    me: string | null;
    /** Takes what a change answered. */
    took: (answer: { data?: DocumentView; error?: { error: string } }) => void;
    /** It was purged. */
    ongone: () => void;
  } = $props();

  const path = $derived({ space, document: document.id });
  let folders = $state<Folder[]>([]);
  let links = $state<Link[]>([]);
  /** What the administration allows new links. */
  let rules = $state<Schemas["LinkRulesView"] | null>(null);
  let folderName = $state("");
  let reason = $state("");
  let error = $state("");
  let newLink = $state({ exactly_this: false, expires: "", password: "", download: false });
  let made = $state<string | null>(null);

  /** A server knows the whole address of a link; one's own program only its path. */
  const address = (path: string) => (atServer ? location.origin + path : path);

  const mine = $derived(me != null && document.owner === me);
  const notFiled = $derived(folders.filter((f) => !document.folders.some((d) => d.id === f.id)));

  async function load() {
    const [f, l, r] = await Promise.all([
      api.GET("/api/v1/spaces/{space}/folders", { params: { path: { space } } }),
      api.GET("/api/v1/spaces/{space}/documents/{document}/links", { params: { path } }),
      api.GET("/api/v1/spaces/{space}/link-rules", { params: { path: { space } } }),
    ]);
    folders = f.data ?? [];
    links = l.data ?? [];
    rules = r.data ?? null;
    if (l.error) error = l.error.error;
  }

  async function file(event: SubmitEvent) {
    event.preventDefault();
    const name = folderName.trim();
    if (!name) return;
    let folder = folders.find((f) => f.name === name)?.id;
    if (!folder) {
      const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/folders", {
        params: { path: { space } },
        body: { name },
      });
      error = problem?.error ?? "";
      folder = data?.id;
    }
    if (!folder) return;
    took(await api.POST("/api/v1/spaces/{space}/documents/{document}/folders", { params: { path }, body: { folder } }));
    folderName = "";
    await load();
  }

  async function unfile(folder: string) {
    const params = { path: { ...path, folder } };
    took(await api.DELETE("/api/v1/spaces/{space}/documents/{document}/folders/{folder}", { params }));
  }

  async function setOwner(owner: string) {
    took(await api.PUT("/api/v1/spaces/{space}/documents/{document}/owner", { params: { path }, body: { owner } }));
  }

  async function setPrivate(hidden: boolean) {
    const body = hidden ? { grants: [] } : { grants: [{ to: "space" as const }] };
    took(await api.PUT("/api/v1/spaces/{space}/documents/{document}/audience", { params: { path }, body }));
  }

  async function lock(event: SubmitEvent) {
    event.preventDefault();
    took(await api.POST("/api/v1/spaces/{space}/documents/{document}/locks", { params: { path }, body: { reason } }));
    reason = "";
  }

  async function unlock(lock: string) {
    const params = { path: { ...path, lock } };
    took(await api.DELETE("/api/v1/spaces/{space}/documents/{document}/locks/{lock}", { params }));
  }

  async function makeLink(event: SubmitEvent) {
    event.preventDefault();
    const { data, error: problem } = await api.POST("/api/v1/spaces/{space}/documents/{document}/links", {
      params: { path },
      body: {
        exactly_this: newLink.exactly_this,
        expires: newLink.expires || null,
        password: newLink.password || null,
        download: newLink.download,
      },
    });
    error = problem ? refused(problem) : "";
    if (data) {
      made = address(data.path);
      newLink = { exactly_this: false, expires: "", password: "", download: false };
      await load();
    }
  }

  async function revoke(link: string) {
    const { error: problem } = await api.DELETE("/api/v1/spaces/{space}/links/{link}", {
      params: { path: { space, link } },
    });
    error = problem?.error ?? "";
    await load();
  }

  async function purge() {
    if (!document.held_back && !confirm(t("doc.purgeConfirm", { title: document.title }))) return;
    let held = document.held_back;
    for (;;) {
      const code = held ? confirmed(held, document.title) : undefined;
      if (held && !code) return;
      const { error: problem } = await api.POST("/api/v1/spaces/{space}/documents/{document}/purge", {
        params: { path, query: { confirmed: code } },
      });
      if (!problem) return ongone();
      held = problem.held_back;
      if (!held) {
        error = problem.error;
        return;
      }
      // Something came in meanwhile: it is shown, and asked anew.
      took({ data: { ...document, held_back: held } });
    }
  }

  $effect(() => {
    void [space, document.id];
    load();
  });
</script>

{#if error}<p class="error">{error}</p>{/if}

<h2>{t("doc.folders")}</h2>
<p>
  {#each document.folders as f (f.id)}
    <span class="label">{f.name} <button class="link small" aria-label={t("doc.unfile", { folder: f.name })} onclick={() => unfile(f.id)}>×</button></span>
  {/each}
</p>
<form class="row" onsubmit={file}>
  <input bind:value={folderName} list="folders-{document.id}" placeholder={t("doc.fileInto")} aria-label={t("doc.fileInto")} />
  <datalist id="folders-{document.id}">
    {#each notFiled as f (f.id)}<option value={f.name}></option>{/each}
  </datalist>
  <button type="submit" disabled={!folderName.trim()}>+</button>
</form>

<h2>{t("doc.access")}</h2>
<dl>
  <dt>{t("doc.owner")}</dt>
  <dd>
    {document.owner === "space" ? t("doc.ownerSpace") : mine ? t("doc.ownerYou") : document.owner}
    {#if document.owner !== "space"}
      <button class="link small" onclick={() => setOwner("space")}>{t("doc.toSpace")}</button>
    {:else if me}
      <button class="link small" onclick={() => me && setOwner(me)}>{t("doc.toMe")}</button>
    {/if}
  </dd>
  <dt>{t("doc.audience")}</dt>
  <dd>
    <label class="check">
      <input type="checkbox" checked={document.private} onchange={(e) => setPrivate(e.currentTarget.checked)} />
      {t("doc.private")}
    </label>
  </dd>
</dl>

<h2>{t("doc.locks")}</h2>
{#each document.locks as l (l.id)}
  <p>
    {t("doc.lockedBecause", { reason: l.reason })} · {new Date(l.at).toLocaleDateString()}
    {#if l.rule}· {t("doc.byRule", { rule: l.rule })}{/if}
    <button class="link small" onclick={() => unlock(l.id)}>{t("doc.unlock")}</button>
  </p>
{/each}
{#if !document.trashed}
  <form class="row" onsubmit={lock}>
    <input bind:value={reason} placeholder={t("doc.lockReason")} aria-label={t("doc.lockReason")} />
    <button type="submit" disabled={!reason.trim()}>{t("doc.lock")}</button>
  </form>
{/if}

<h2>{t("link.title")}</h2>
<p class="note">{t(atServer ? "account.linkHint" : "link.hint")}</p>
{#if made}<p class="note">{t(atServer ? "account.linkMade" : "link.made", { path: made })}</p>{/if}
<ul class="versions">
  {#each links as l (l.id)}
    <li>
      <LinkLine link={l} onrevoke={() => revoke(l.id)} />
    </li>
  {/each}
</ul>
{#if rules && !rules.allowed}
  <p class="note">{rule("links.allowed")}</p>
{:else}
  {#if rules?.max_days != null}<p class="note">{t("link.atMost", { days: rules.max_days })}</p>{/if}
  <form class="row wrap" onsubmit={makeLink}>
    <label class="check"><input type="checkbox" bind:checked={newLink.exactly_this} /> {t("link.exactly")}</label>
    <label class="check"><input type="checkbox" bind:checked={newLink.download} disabled={rules?.download === false} /> {t("link.download")}</label>
    <label>{t("link.expires")} <input type="date" bind:value={newLink.expires} max={lastDay(rules?.max_days)} required={rules?.expiry_required} /></label>
    <input type="password" bind:value={newLink.password} placeholder={t("link.password")} aria-label={t("link.password")} autocomplete="new-password" required={rules?.password_required} />
    <button type="submit">{t("link.make")}</button>
  </form>
{/if}

{#if document.trashed && !document.locked}
  <p><button class="danger" onclick={purge}>{t("doc.purge")}</button></p>
  {#if document.held_back}<p class="note">{t("held.purge", { by: heldBy(document.held_back) })}</p>{/if}
{/if}
