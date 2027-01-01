<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- Every guest link of a space: what it leads to, whether it is open, and revoking it. -->
<script lang="ts">
  import { api, type Schemas } from "./lib/api";
  import LinkLine from "./LinkLine.svelte";
  import { t } from "./lib/i18n.svelte";

  let { space }: { space: string } = $props();

  let links = $state<Schemas["SpaceLinkView"][] | null>(null);
  let closedOnly = $state(false);
  let error = $state("");

  const closed = $derived((links ?? []).filter((l) => !l.open));
  const shown = $derived(closedOnly ? closed : (links ?? []));

  async function load(of: string) {
    const { data, error: problem } = await api.GET("/api/v1/spaces/{space}/links", { params: { path: { space: of } } });
    // Another space was chosen meanwhile.
    if (of !== space) return;
    links = data ?? null;
    error = problem?.error ?? "";
  }

  async function revoke(link: string) {
    const { error: problem } = await api.DELETE("/api/v1/spaces/{space}/links/{link}", {
      params: { path: { space, link } },
    });
    await load(space);
    if (problem) error = problem.error;
  }

  $effect(() => {
    links = null;
    closedOnly = false;
    load(space);
  });
</script>

<h2>{t("link.title")}</h2>
<p class="note">{t("link.allHint")}</p>
{#if error}<p class="error">{error}</p>{/if}
{#if links && !links.length}<p class="note">{t("link.none")}</p>{/if}
{#if closed.length || closedOnly}
  <label class="check"><input type="checkbox" bind:checked={closedOnly} /> {t("link.closedOnly", { n: closed.length })}</label>
{/if}
<ul class="versions links">
  {#each shown as l (l.id)}
    <li>
      <LinkLine link={l} title={l.title} onrevoke={() => revoke(l.id)} />
    </li>
  {/each}
</ul>
